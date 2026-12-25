//! Native multiline WGSL editor for the Code tab: UTF-8 selections, IME
//! input, clipboard, local undo/redo, scrolling, syntax colors and inline
//! diagnostics. Document history is touched only when code is applied.
use crate::platform::Instant;
use crate::theme::Colors;
use gpui::{prelude::*, *};
use std::ops::Range;
use std::time::Duration;
use supersolid_render::ShaderDiagnostic;
use unicode_segmentation::UnicodeSegmentation;

const ROW: f32 = 18.0;
const FONT: f32 = 12.0;
const GUTTER: f32 = 46.0;
/// Space between the gutter and the first character.
const TEXT_INSET: f32 = 4.0;
/// Space kept free right of the caret when its line scrolls sideways.
const TEXT_MARGIN: f32 = 8.0;
/// Typing that pauses this long starts a new undo step.
const UNDO_PAUSE: Duration = Duration::from_millis(1000);
/// Undo keeps as many steps as fit in this many bytes of text.
const UNDO_BYTES: usize = 8 * 1024 * 1024;
const INDENT: &str = "    ";
/// The code overview on the right edge: width, and pixels per line.
const MINIMAP: f32 = 72.0;
const MINIMAP_ROW: f32 = 3.0;
#[derive(Clone)]
struct Snapshot {
    text: String,
    cursor: usize,
    anchor: usize,
}
/// Single-character edits that continue one undo step while they follow each
/// other.
#[derive(Clone, Copy, PartialEq)]
enum Run {
    Insert,
    Delete,
}
/// A change to the start of a line: where, how many bytes go, and what comes
/// in their place.
type LineEdit = (usize, usize, &'static str);
pub enum EditorEvent {
    Apply,
    Cancel,
    /// The text changed; the owner schedules a background check.
    Changed,
}
pub struct CodeEditor {
    pub focus: FocusHandle,
    pub text: String,
    pub(crate) colors: Colors,
    /// Problems from the last background check, on body lines.
    pub(crate) diagnostics: Vec<ShaderDiagnostic>,
    cursor: usize,
    anchor: usize,
    marked: Option<Range<usize>>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The run of typing the newest undo step covers, where its caret is and
    /// when it was last extended.
    run: Option<(Run, usize, Instant)>,
    /// Pixels scrolled down and to the right.
    scroll: f32,
    scroll_x: Pixels,
    /// The caret moved, so the next prepaint scrolls sideways to it.
    reveal_x: bool,
    /// Width of the widest line, from the last prepaint.
    content_width: Pixels,
    bounds: Option<Bounds<Pixels>>,
    lines: Vec<(usize, ShapedLine)>,
    selecting: bool,
}
impl EventEmitter<EditorEvent> for CodeEditor {}
impl CodeEditor {
    pub(crate) fn new(text: String, colors: Colors, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            text,
            colors,
            diagnostics: Vec::new(),
            cursor: 0,
            anchor: 0,
            marked: None,
            undo: Vec::new(),
            redo: Vec::new(),
            run: None,
            scroll: 0.,
            scroll_x: px(0.),
            reveal_x: false,
            content_width: px(0.),
            bounds: None,
            lines: Vec::new(),
            selecting: false,
        }
    }
    /// Show another material's code: a fresh document with no local history.
    pub(crate) fn load(&mut self, text: String, cx: &mut Context<Self>) {
        self.text = text;
        self.cursor = 0;
        self.anchor = 0;
        self.marked = None;
        self.undo.clear();
        self.redo.clear();
        self.run = None;
        self.scroll = 0.;
        self.scroll_x = px(0.);
        self.diagnostics.clear();
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }
    /// Replace the whole text as one local undo step (presets).
    pub(crate) fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let all = 0..self.text.len();
        self.replace(all, text, cx);
        self.cursor = 0;
        self.anchor = 0;
        self.scroll = 0.;
    }
    /// Put the caret at a 1-based line and byte column and show it.
    pub(crate) fn goto(&mut self, line: u32, column: u32, cx: &mut Context<Self>) {
        let mut offset = 0;
        for (index, text) in self.text.split('\n').enumerate() {
            if index + 1 == line as usize {
                let column = (column.max(1) as usize - 1).min(text.len());
                let mut at = offset + column;
                while !self.text.is_char_boundary(at) {
                    at -= 1;
                }
                self.move_to(at, false, cx);
                return;
            }
            offset += text.len() + 1;
        }
    }
    fn visible_rows(&self) -> usize {
        self.bounds
            .map_or(16, |b| (f32::from(b.size.height) / ROW).floor() as usize)
            .max(1)
    }
    fn range(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
            anchor: self.anchor,
        }
    }
    fn restore(&mut self, state: Snapshot, cx: &mut Context<Self>) {
        self.text = state.text;
        self.cursor = state.cursor;
        self.anchor = state.anchor;
        self.marked = None;
        self.run = None;
        self.reveal();
        cx.emit(EditorEvent::Changed);
    }
    pub fn undo(&mut self, redo: bool, cx: &mut Context<Self>) {
        let previous = if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        };
        if let Some(previous) = previous {
            let current = self.snapshot();
            if redo {
                self.undo.push(current);
            } else {
                self.redo.push(current);
            }
            self.restore(previous, cx);
            cx.notify();
        }
    }
    /// Put `value` in place of `range` and the caret after it. Returns the
    /// range `value` now covers, or `None` when it cannot go in: text with a
    /// NUL, or more than a shader may hold.
    fn replace(
        &mut self,
        range: Range<usize>,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let value = value
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', INDENT);
        if value.contains('\0')
            || self.text.len() - range.len() + value.len() > supersolid_core::MAX_SHADER_BYTES
        {
            return None;
        }
        let covered = range.start..range.start + value.len();
        if self.text[range.clone()] != value {
            self.record(&range, &value);
            self.redo.clear();
            self.text.replace_range(range, &value);
            cx.emit(EditorEvent::Changed);
        }
        self.cursor = covered.end;
        self.anchor = self.cursor;
        self.marked = None;
        self.reveal();
        cx.notify();
        Some(covered)
    }
    /// Make the state before an edit an undo step, unless the edit continues
    /// the newest one: the next character of the same run of typing, or
    /// another update of the same input method composition.
    fn record(&mut self, range: &Range<usize>, value: &str) {
        if self.marked.as_ref() == Some(range) {
            return;
        }
        let removed = &self.text[range.clone()];
        let single = |text: &str| text != "\n" && text.graphemes(true).count() == 1;
        let run = if removed.is_empty() && single(value) {
            Some((Run::Insert, range.end, range.start + value.len()))
        } else if value.is_empty() && single(removed) {
            Some((Run::Delete, self.cursor, range.start))
        } else {
            None
        };
        let now = Instant::now();
        let continues = run.is_some_and(|(kind, from, _)| {
            self.run.is_some_and(|(last, caret, at)| {
                last == kind && caret == from && now.duration_since(at) < UNDO_PAUSE
            })
        });
        self.run = run.map(|(kind, _, to)| (kind, to, now));
        if continues {
            return;
        }
        self.undo.push(self.snapshot());
        let mut bytes: usize = self.undo.iter().map(|step| step.text.len()).sum();
        let mut dropped = 0;
        while bytes > UNDO_BYTES && dropped + 1 < self.undo.len() {
            bytes -= self.undo[dropped].text.len();
            dropped += 1;
        }
        self.undo.drain(..dropped);
    }
    /// The last row the view can scroll to the top.
    fn last_row(&self) -> usize {
        self.text.lines().count().saturating_sub(1)
    }
    fn scroll_to_row(&mut self, row: usize) {
        self.scroll = row as f32 * ROW;
    }
    /// The first row in view and how many of its pixels are scrolled away.
    fn first_row(&self) -> (usize, f32) {
        let row = (self.scroll / ROW).floor();
        (row as usize, self.scroll - row * ROW)
    }
    /// Scroll by a wheel or trackpad movement, in pixels.
    fn scroll_by(&mut self, delta: Point<Pixels>, cx: &mut Context<Self>) {
        self.scroll = (self.scroll - f32::from(delta.y)).clamp(0., self.last_row() as f32 * ROW);
        let hidden = self.bounds.map_or(px(0.), |bounds| {
            self.content_width + px(TEXT_MARGIN) - text_width(bounds)
        });
        self.scroll_x = (self.scroll_x - delta.x).min(hidden).max(px(0.));
        // The reader is looking elsewhere: leave the caret where it is.
        self.reveal_x = false;
        cx.notify();
    }
    /// Scroll the caret into view. Prepaint does the sideways part, where the
    /// line's glyphs are shaped.
    fn reveal(&mut self) {
        let line = self.text[..self.cursor]
            .bytes()
            .filter(|b| *b == b'\n')
            .count();
        let last = line.saturating_sub(self.visible_rows().saturating_sub(2));
        self.scroll = self.scroll.min(line as f32 * ROW).max(last as f32 * ROW);
        self.reveal_x = true;
    }
    fn move_to(&mut self, offset: usize, select: bool, cx: &mut Context<Self>) {
        self.cursor = offset.min(self.text.len());
        if !select {
            self.anchor = self.cursor;
        }
        self.marked = None;
        self.run = None;
        self.reveal();
        cx.notify();
    }
    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |n| n + 1)
    }
    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |n| self.cursor + n)
    }
    /// The start of the character before the caret, as a reader sees
    /// characters: an emoji or an accented letter is one.
    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }
    fn next(&self) -> usize {
        self.text[self.cursor..]
            .graphemes(true)
            .next()
            .map_or(self.text.len(), |c| self.cursor + c.len())
    }
    fn vertical(&self, down: bool) -> usize {
        let start = self.line_start();
        let col = self.text[start..self.cursor].graphemes(true).count();
        let target = if down {
            (self.line_end() + 1).min(self.text.len())
        } else if start == 0 {
            0
        } else {
            self.text[..start - 1].rfind('\n').map_or(0, |i| i + 1)
        };
        let line = self.text[target..].split('\n').next().unwrap_or("");
        target
            + line
                .grapheme_indices(true)
                .nth(col)
                .map_or(line.len(), |(i, _)| i)
    }
    /// The whole lines the selection touches. A selection that ends at the
    /// start of a line leaves that line out.
    fn selected_lines(&self) -> Range<usize> {
        let range = self.range();
        let start = self.text[..range.start].rfind('\n').map_or(0, |n| n + 1);
        let last = if range.end > start && self.text[..range.end].ends_with('\n') {
            range.end - 1
        } else {
            range.end
        };
        let end = self.text[last..]
            .find('\n')
            .map_or(self.text.len(), |n| last + n);
        start..end
    }
    /// Change the start of every selected line. The lines stay selected, so
    /// the same key works on them again; without a selection the caret keeps
    /// its place in the text.
    fn edit_lines(&mut self, edit: impl Fn(&str) -> LineEdit, cx: &mut Context<Self>) {
        let lines = self.selected_lines();
        let selection = !self.range().is_empty();
        let column = self.cursor - lines.start;
        let mut caret = column;
        let mut block = String::new();
        for (index, line) in self.text[lines.clone()].split('\n').enumerate() {
            let (at, removed, inserted) = edit(line);
            if index > 0 {
                block.push('\n');
            } else if column >= at {
                caret = at + inserted.len() + (column - at).saturating_sub(removed);
            }
            block.push_str(&line[..at]);
            block.push_str(inserted);
            block.push_str(&line[at + removed..]);
        }
        let Some(covered) = self.replace(lines, &block, cx) else {
            return;
        };
        if selection {
            self.anchor = covered.start;
            self.cursor = covered.end;
        } else {
            self.cursor = covered.start + caret;
            self.anchor = self.cursor;
        }
        self.reveal();
    }
    /// Indent the selected lines by one step, or take one away.
    fn indent_lines(&mut self, outdent: bool, cx: &mut Context<Self>) {
        self.edit_lines(
            |line| {
                if outdent {
                    let spaces = line.bytes().take_while(|b| *b == b' ').count();
                    (0, spaces.min(INDENT.len()), "")
                } else if line.is_empty() {
                    (0, 0, "")
                } else {
                    (0, 0, INDENT)
                }
            },
            cx,
        );
    }
    /// Toggle `// ` at the start of every selected line.
    fn toggle_comment(&mut self, cx: &mut Context<Self>) {
        let commented = self.text[self.selected_lines()]
            .lines()
            .filter(|line| !line.trim().is_empty())
            .all(|line| line.trim_start().starts_with("//"));
        self.edit_lines(
            |line| {
                let indent = line.len() - line.trim_start().len();
                let rest = &line[indent..];
                if !commented {
                    (0, 0, if rest.is_empty() { "" } else { "// " })
                } else if rest.starts_with("// ") {
                    (indent, 3, "")
                } else if rest.starts_with("//") {
                    (indent, 2, "")
                } else {
                    (0, 0, "")
                }
            },
            cx,
        );
    }
    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = e.keystroke.key.as_str();
        let m = e.keystroke.modifiers;
        let range = self.range();
        match key {
            "escape" => cx.emit(EditorEvent::Cancel),
            "enter" if crate::command_modifier(m) || m.control => cx.emit(EditorEvent::Apply),
            "enter" => {
                let before = &self.text[self.line_start()..self.cursor];
                let mut indent: String = before.chars().take_while(|c| *c == ' ').collect();
                if before.trim_end().ends_with('{') {
                    indent.push_str("    ");
                }
                self.replace(range, &format!("\n{indent}"), cx);
            }
            "tab" if m.shift => self.indent_lines(true, cx),
            "tab" if self.text[range.clone()].contains('\n') => self.indent_lines(false, cx),
            "tab" => {
                self.replace(range, INDENT, cx);
            }
            "backspace" => {
                let range = if range.is_empty() {
                    self.previous()..self.cursor
                } else {
                    range
                };
                self.replace(range, "", cx);
            }
            "delete" => {
                let range = if range.is_empty() {
                    self.cursor..self.next()
                } else {
                    range
                };
                self.replace(range, "", cx);
            }
            "left" => self.move_to(
                if crate::command_modifier(m) {
                    self.line_start()
                } else if !m.shift && !range.is_empty() {
                    range.start
                } else {
                    self.previous()
                },
                m.shift,
                cx,
            ),
            "right" => self.move_to(
                if crate::command_modifier(m) {
                    self.line_end()
                } else if !m.shift && !range.is_empty() {
                    range.end
                } else {
                    self.next()
                },
                m.shift,
                cx,
            ),
            "home" => self.move_to(self.line_start(), m.shift, cx),
            "end" => self.move_to(self.line_end(), m.shift, cx),
            "up" => self.move_to(
                if crate::command_modifier(m) {
                    0
                } else {
                    self.vertical(false)
                },
                m.shift,
                cx,
            ),
            "down" => self.move_to(
                if crate::command_modifier(m) {
                    self.text.len()
                } else {
                    self.vertical(true)
                },
                m.shift,
                cx,
            ),
            "a" if crate::command_modifier(m) => {
                self.anchor = 0;
                self.cursor = self.text.len();
                self.run = None;
                self.reveal();
                cx.notify();
            }
            "c" | "x" if crate::command_modifier(m) => {
                if !range.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.text[range.clone()].into(),
                    ));
                }
                if key == "x" {
                    self.replace(range, "", cx);
                }
            }
            "v" if crate::command_modifier(m) => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.replace(range, &text, cx);
                }
            }
            "z" if crate::command_modifier(m) => self.undo(m.shift, cx),
            "/" if crate::command_modifier(m) => self.toggle_comment(cx),
            _ => return, // Text input and IME are delivered by EntityInputHandler.
        }
        cx.stop_propagation();
    }
    fn mouse_index(&self, point: Point<Pixels>) -> usize {
        let Some(bounds) = self.bounds else {
            return 0;
        };
        let y = f32::from(point.y - bounds.top()) + self.first_row().1;
        let row = ((y / ROW).floor().max(0.) as usize).min(self.lines.len().saturating_sub(1));
        self.lines
            .get(row)
            .map_or(self.text.len(), |(start, line)| {
                start
                    + line.closest_index_for_x(
                        point.x - bounds.left() - px(GUTTER + TEXT_INSET) + self.scroll_x,
                    )
            })
    }
    fn utf8(&self, utf16: usize) -> usize {
        let mut count = 0;
        for (i, c) in self.text.char_indices() {
            if count >= utf16 {
                return i;
            }
            count += c.len_utf16();
        }
        self.text.len()
    }
    fn utf16(&self, utf8: usize) -> usize {
        self.text[..utf8].encode_utf16().count()
    }
    fn utf8_range(&self, r: Range<usize>) -> Range<usize> {
        self.utf8(r.start)..self.utf8(r.end)
    }
}
impl EntityInputHandler for CodeEditor {
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let r = self.utf8_range(r);
        *actual = Some(self.utf16(r.start)..self.utf16(r.end));
        Some(self.text[r].into())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let r = self.range();
        Some(UTF16Selection {
            range: self.utf16(r.start)..self.utf16(r.end),
            reversed: self.cursor < self.anchor,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|r| self.utf16(r.start)..self.utf16(r.end))
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = r
            .map(|r| self.utf8_range(r))
            .or(self.marked.clone())
            .unwrap_or(self.range());
        let end = r.end;
        // A run of typing continues; accepting a composition ends its step.
        let composed = self.marked.is_some();
        if self.replace(r, text, cx).is_none() {
            self.cursor = end;
            self.anchor = end;
        }
        // Accepted text is ordinary text even when it was already in place,
        // so the next thing typed goes after it, not over it.
        self.marked = None;
        if composed {
            self.run = None;
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = r
            .map(|r| self.utf8_range(r))
            .or(self.marked.clone())
            .unwrap_or(self.range());
        self.run = None;
        let covered = self.replace(r, text, cx);
        self.run = None;
        self.marked = covered.clone().filter(|covered| !covered.is_empty());
        if self.marked.is_none() && self.undo.last().is_some_and(|step| step.text == self.text) {
            // A cancelled composition changed nothing, so it is no step.
            self.undo.pop();
        }
        if let (Some(covered), Some(selection)) = (covered, selection) {
            let base = self.utf16(covered.start);
            let r = self.utf8_range(base + selection.start..base + selection.end);
            self.anchor = r.start;
            self.cursor = r.end;
        }
    }
    fn bounds_for_range(
        &mut self,
        r: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let index = self.utf8(r.start);
        let bounds = self.bounds?;
        for (row, (start, line)) in self.lines.iter().enumerate() {
            if index >= *start && index <= start + line.text.len() {
                return Some(Bounds::new(
                    point(
                        bounds.left() + px(GUTTER + TEXT_INSET) + line.x_for_index(index - start)
                            - self.scroll_x,
                        bounds.top() + px(row as f32 * ROW - self.first_row().1),
                    ),
                    size(px(2.), px(ROW)),
                ));
            }
        }
        Some(bounds)
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.utf16(self.mouse_index(point)))
    }
}

/// Syntax classes the editor colors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Token {
    Plain,
    Comment,
    /// The `@ui` marker of a parameter directive.
    Annotation,
    Keyword,
    Type,
    Number,
    Function,
    /// WGSL built-in functions such as `mix` and `normalize`.
    Builtin,
    Library,
    Contract,
}

const KEYWORDS: &[&str] = &[
    "let", "var", "const", "fn", "if", "else", "for", "loop", "while", "return", "break",
    "continue", "switch", "case", "default", "true", "false", "struct", "discard",
];
const TYPES: &[&str] = &[
    "f32", "i32", "u32", "bool", "vec2", "vec3", "vec4", "vec2f", "vec3f", "vec4f", "vec2i",
    "vec3i", "vec4i", "vec2u", "vec3u", "vec4u", "mat2x2", "mat3x3", "mat4x4", "array",
];
/// Kinds a `// @ui` directive declares.
const DIRECTIVE_TYPES: &[&str] = &["float", "int", "bool", "color"];
const BUILTINS: &[&str] = &[
    "abs",
    "acos",
    "all",
    "any",
    "asin",
    "atan",
    "atan2",
    "ceil",
    "clamp",
    "cos",
    "cosh",
    "cross",
    "degrees",
    "determinant",
    "distance",
    "dot",
    "dpdx",
    "dpdy",
    "exp",
    "exp2",
    "faceForward",
    "floor",
    "fma",
    "fract",
    "fwidth",
    "inverseSqrt",
    "length",
    "log",
    "log2",
    "max",
    "min",
    "mix",
    "modf",
    "normalize",
    "pow",
    "radians",
    "reflect",
    "refract",
    "round",
    "saturate",
    "select",
    "sign",
    "sin",
    "sinh",
    "smoothstep",
    "sqrt",
    "step",
    "tan",
    "tanh",
    "transpose",
    "trunc",
];

/// Split one line into colored spans. Block comments are not tracked across
/// lines; custom surface bodies use line comments. A `// @ui` directive is
/// colored like code after its marker, so its kind, name and range read.
fn tokenize(line: &str) -> Vec<(Range<usize>, Token)> {
    let mut spans = Vec::new();
    tokenize_into(line, 0, false, &mut spans);
    spans
}

fn tokenize_into(line: &str, base: usize, directive: bool, spans: &mut Vec<(Range<usize>, Token)>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if !directive && c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let rest = &line[i..];
            let body = rest.trim_start_matches('/').trim_start();
            if let Some(after) = body.strip_prefix("@ui") {
                let marker = i + (rest.len() - body.len());
                spans.push((base + i..base + marker, Token::Comment));
                spans.push((base + marker..base + marker + 3, Token::Annotation));
                let tail = marker + 3;
                debug_assert_eq!(line.len() - tail, after.len());
                tokenize_into(&line[tail..], base + tail, true, spans);
            } else {
                spans.push((base + i..base + bytes.len(), Token::Comment));
            }
            break;
        }
        let leading_dot =
            !directive && c == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit);
        if c.is_ascii_digit() || leading_dot {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || (bytes[i] == b'.' && !(directive && bytes.get(i + 1) == Some(&b'.')))
                    || ((bytes[i] == b'-' || bytes[i] == b'+')
                        && matches!(bytes[i - 1], b'e' | b'E')))
            {
                i += 1;
            }
            spans.push((base + start..base + i, Token::Number));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let after = line[i..].trim_start();
            let token = if directive {
                if DIRECTIVE_TYPES.contains(&word) {
                    Token::Type
                } else {
                    Token::Plain
                }
            } else if KEYWORDS.contains(&word) {
                Token::Keyword
            } else if TYPES.contains(&word) {
                Token::Type
            } else if word == "surface" || word == "input" {
                Token::Contract
            } else if word.starts_with("ss_") {
                Token::Library
            } else if BUILTINS.contains(&word) && after.starts_with('(') {
                Token::Builtin
            } else if after.starts_with('(') || after.starts_with('<') {
                Token::Function
            } else {
                Token::Plain
            };
            spans.push((base + start..base + i, token));
            continue;
        }
        let start = i;
        i += line[i..].chars().next().map_or(1, char::len_utf8);
        spans.push((base + start..base + i, Token::Plain));
    }
}

fn token_color(colors: &Colors, token: Token) -> u32 {
    // One hue per class, none of them the danger red the error line uses
    // and each well apart from its neighbours on the wheel; light themes
    // use deeper tones of the same hues for contrast.
    let pick = |dark: u32, light: u32| if colors.dark { dark } else { light };
    match token {
        Token::Plain | Token::Function => colors.text,
        Token::Comment => colors.text_faint,
        Token::Annotation => pick(0x6ccfb2, 0x17785c),
        Token::Keyword => pick(0xf283a8, 0xb8336a),
        Token::Type => pick(0x74aaff, 0x2463b8),
        Token::Number => pick(0xf5a96b, 0xb4531a),
        Token::Builtin => pick(0x5fd3e8, 0x0f7891),
        Token::Library => pick(0x8fdc8a, 0x2e7d32),
        Token::Contract => pick(0xe8c468, 0x8a6a00),
    }
}

/// How a token's text is set beyond its colour: keywords and the `@ui`
/// marker in bold, comments in italics, the marker on a faint wash so a
/// parameter line stands out from ordinary comments.
fn token_face(colors: &Colors, token: Token, font: &Font) -> (Font, Option<Hsla>) {
    let mut font = font.clone();
    let mut wash = None;
    match token {
        Token::Keyword => font.weight = FontWeight::BOLD,
        Token::Annotation => {
            font.weight = FontWeight::BOLD;
            wash = Some(crate::ui::tokens::tint(token_color(colors, token), 0.16));
        }
        Token::Library | Token::Contract => font.weight = FontWeight::MEDIUM,
        Token::Comment => font.style = FontStyle::Italic,
        _ => {}
    }
    (font, wash)
}

/// The bracket pair at the caret: the bracket just before or just after it
/// and its partner, as byte offsets. Line comments are skipped.
fn bracket_pair(text: &str, cursor: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    // Which bytes sit in a line comment, worked out once.
    let mut comment = vec![false; bytes.len()];
    let mut offset = 0;
    for line in text.split('\n') {
        if let Some(at) = line.find("//") {
            comment[offset + at..offset + line.len()].fill(true);
        }
        offset += line.len() + 1;
    }
    let in_comment = |at: usize| comment.get(at).copied().unwrap_or(false);
    let candidates = [cursor.checked_sub(1), Some(cursor)];
    for at in candidates.into_iter().flatten() {
        let Some(&c) = bytes.get(at) else {
            continue;
        };
        let (open, close, forward) = match c {
            b'(' => (b'(', b')', true),
            b'[' => (b'[', b']', true),
            b'{' => (b'{', b'}', true),
            b')' => (b'(', b')', false),
            b']' => (b'[', b']', false),
            b'}' => (b'{', b'}', false),
            _ => continue,
        };
        if in_comment(at) {
            continue;
        }
        let mut depth = 0i32;
        let found = if forward {
            (at..bytes.len()).find(|&i| {
                if bytes[i] == open && !in_comment(i) {
                    depth += 1;
                } else if bytes[i] == close && !in_comment(i) {
                    depth -= 1;
                }
                depth == 0
            })
        } else {
            (0..=at).rev().find(|&i| {
                if bytes[i] == close && !in_comment(i) {
                    depth += 1;
                } else if bytes[i] == open && !in_comment(i) {
                    depth -= 1;
                }
                depth == 0
            })
        };
        if let Some(other) = found {
            return Some((at.min(other), at.max(other)));
        }
    }
    None
}

/// Width of the part of `bounds` that shows code.
fn text_width(bounds: Bounds<Pixels>) -> Pixels {
    (bounds.size.width - px(GUTTER + TEXT_INSET + MINIMAP)).max(px(0.))
}

struct CodeElement {
    editor: Entity<CodeEditor>,
}
struct CodePaint {
    lines: Vec<(usize, ShapedLine)>,
    numbers: Vec<ShapedLine>,
    first_row: usize,
    /// How far up the first row starts, scrolled partly out of view.
    offset: Pixels,
    /// Inline problem messages, by visible row.
    notes: Vec<(usize, ShapedLine, bool)>,
    /// The bracket pair at the caret, as byte offsets.
    brackets: Option<(usize, usize)>,
    /// Every line's spans for the minimap: (row, column, length, color).
    overview: Vec<(usize, usize, usize, u32)>,
    total_rows: usize,
    visible_rows: usize,
}
// GPUI 0.3 implements `IntoElement` for every `Element`.
impl Element for CodeElement {
    type RequestLayoutState = ();
    type PrepaintState = CodePaint;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> CodePaint {
        let editor = self.editor.read(cx);
        let (first_row, hidden) = editor.first_row();
        let rows = (((f32::from(bounds.size.height) + hidden) / ROW).ceil() as usize).max(1);
        let mut offset = 0;
        let mut lines = Vec::new();
        let mut numbers = Vec::new();
        let font = window.text_style().font();
        let colors = editor.colors;
        let errors: Vec<u32> = editor.diagnostics.iter().map(|d| d.line).collect();
        let shape = |window: &mut Window, text: String, runs: Vec<TextRun>| {
            window
                .text_system()
                .shape_line(text.into(), px(FONT), &runs, None)
        };
        let run = |len: usize, color: u32| TextRun {
            len,
            font: font.clone(),
            color: rgb(color).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let styled = |len: usize, token: Token| {
            let (font, wash) = token_face(&colors, token, &font);
            TextRun {
                len,
                font,
                color: rgb(token_color(&colors, token)).into(),
                background_color: wash,
                underline: None,
                strikethrough: None,
            }
        };
        let mut scroll_x = editor.scroll_x;
        let mut reveal_x = editor.reveal_x;
        // Rows out of view are not shaped; the font has one advance, so their
        // length gives their width.
        let advance = shape(window, "0".into(), vec![run(1, colors.text)]).width;
        let mut content_width = px(0.);
        let cursor_line = editor.text[..editor.cursor].matches('\n').count();
        let mut overview = Vec::new();
        let mut notes = Vec::new();
        let mut total_rows = 0;
        for (row, text) in editor.text.split('\n').enumerate() {
            total_rows = row + 1;
            content_width = content_width.max(advance * text.chars().count() as f32);
            for (range, token) in tokenize(text) {
                if token != Token::Plain || !text[range.clone()].trim().is_empty() {
                    overview.push((row, range.start, range.len(), token_color(&colors, token)));
                }
            }
            if row >= first_row && lines.len() < rows {
                let number = (row + 1) as u32;
                let mut note_width = px(0.);
                if let Some(problem) = editor.diagnostics.iter().find(|d| d.line == number) {
                    let message = problem
                        .message
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    let ink = if problem.error {
                        colors.danger
                    } else {
                        colors.warning
                    };
                    let note = shape(window, message.clone(), vec![run(message.len(), ink)]);
                    note_width = px(NOTE_GAP) + note.width;
                    notes.push((lines.len(), note, problem.error));
                }
                let runs: Vec<TextRun> = if text.is_empty() {
                    vec![run(0, colors.text)]
                } else {
                    tokenize(text)
                        .into_iter()
                        .map(|(range, token)| styled(range.len(), token))
                        .collect()
                };
                let line = shape(window, text.into(), runs);
                content_width = content_width.max(line.width + note_width);
                if reveal_x && editor.cursor >= offset && editor.cursor <= offset + text.len() {
                    let x = line.x_for_index(editor.cursor - offset);
                    let width = (text_width(bounds) - px(TEXT_MARGIN)).max(px(20.));
                    scroll_x = scroll_x.min(x).max(x - width).max(px(0.));
                    reveal_x = false;
                }
                lines.push((offset, line));
                let number = (row + 1) as u32;
                let ink = if errors.contains(&number) {
                    colors.danger
                } else if row == cursor_line {
                    colors.text
                } else {
                    colors.text_faint
                };
                let label = format!("{number:>4}");
                numbers.push(shape(window, label.clone(), vec![run(label.len(), ink)]));
            }
            offset += text.len() + 1;
        }
        let brackets = bracket_pair(&editor.text, editor.cursor);
        self.editor.update(cx, |editor, _| {
            editor.scroll_x = scroll_x;
            editor.reveal_x = reveal_x;
            editor.content_width = content_width;
            editor.bounds = Some(bounds);
        });
        CodePaint {
            lines,
            numbers,
            first_row,
            offset: px(hidden),
            notes,
            brackets,
            overview,
            total_rows,
            visible_rows: rows,
        }
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        paint: &mut CodePaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let editor = self.editor.read(cx);
        let focus = editor.focus.clone();
        let focused = focus.is_focused(window);
        let range = editor.range();
        let cursor = editor.cursor;
        let scroll_x = editor.scroll_x;
        let colors = editor.colors;
        let diagnostics = editor.diagnostics.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );
        let text_bounds = Bounds::new(
            point(bounds.left() + px(GUTTER), bounds.top()),
            size(
                (bounds.size.width - px(GUTTER + MINIMAP)).max(px(0.)),
                bounds.size.height,
            ),
        );
        let offset = paint.offset;
        let row_top = |row: usize| bounds.top() + px(row as f32 * ROW) - offset;
        // Current line and problem lines tint the full width.
        for (row, (start, line)) in paint.lines.iter().enumerate() {
            let end = start + line.text.len();
            let number = (paint.first_row + row + 1) as u32;
            let problem = diagnostics.iter().find(|d| d.line == number);
            let fill_color = match problem {
                Some(d) if d.error => Some(crate::ui::tokens::tint(colors.danger, 0.10)),
                Some(_) => Some(crate::ui::tokens::tint(colors.warning, 0.08)),
                // The caret's line, a little quieter while the editor is
                // not focused.
                None if cursor >= *start && cursor <= end && range.is_empty() => Some(
                    crate::ui::tokens::tint(colors.text, if focused { 0.06 } else { 0.035 }),
                ),
                None => None,
            };
            if let Some(fill_color) = fill_color {
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.left(), row_top(row)),
                        size(bounds.size.width, px(ROW)),
                    ),
                    fill_color,
                ));
            }
        }
        window.with_content_mask(
            Some(ContentMask {
                bounds: text_bounds,
            }),
            |window| {
                for (row, (start, line)) in paint.lines.iter().enumerate() {
                    let origin =
                        point(text_bounds.left() + px(TEXT_INSET) - scroll_x, row_top(row));
                    let end = start + line.text.len();
                    if range.start <= end && range.end > *start {
                        let a = line
                            .x_for_index(range.start.saturating_sub(*start).min(line.text.len()));
                        let b = if range.end > end {
                            line.width + px(7.)
                        } else {
                            line.x_for_index(range.end - start)
                        };
                        window.paint_quad(fill(
                            Bounds::new(
                                point(origin.x + a, origin.y),
                                size((b - a).max(px(1.)), px(ROW)),
                            ),
                            rgb(colors.accent_soft),
                        ));
                    }
                    // Matching brackets: a soft box around both.
                    if let Some((a, b)) = paint.brackets {
                        for at in [a, b] {
                            if at >= *start && at < end {
                                let x0 = line.x_for_index(at - start);
                                let x1 = line.x_for_index(at - start + 1);
                                window.paint_quad(
                                    fill(
                                        Bounds::new(
                                            point(origin.x + x0 - px(1.), origin.y + px(1.)),
                                            size(x1 - x0 + px(2.), px(ROW - 2.)),
                                        ),
                                        crate::ui::tokens::tint(colors.text, 0.12),
                                    )
                                    .border_widths(px(1.))
                                    .border_color(rgb(colors.border_strong))
                                    .corner_radii(px(2.)),
                                );
                            }
                        }
                    }
                    let _ = line.paint(origin, px(ROW), TextAlign::Left, None, window, cx);
                    // The problem's message after the code, so the cause
                    // reads where the squiggle is.
                    for (_, note, _) in paint.notes.iter().filter(|(r, _, _)| *r == row) {
                        let _ = note.paint(
                            point(origin.x + line.width + px(NOTE_GAP), origin.y),
                            px(ROW),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                    // Squiggles under each problem's range on this line.
                    let number = (paint.first_row + row + 1) as u32;
                    for problem in diagnostics.iter().filter(|d| d.line == number) {
                        let len = line.text.len();
                        let from = (problem.column.max(1) as usize - 1).min(len);
                        let to = if problem.length == 0 {
                            len
                        } else {
                            (from + problem.length as usize).min(len)
                        };
                        let (x0, x1) = if from >= to {
                            (px(0.), line.width.max(px(12.)))
                        } else {
                            (line.x_for_index(from), line.x_for_index(to))
                        };
                        squiggle(
                            window,
                            origin.x + x0,
                            origin.x + x1.max(x0 + px(6.)),
                            origin.y + px(ROW - 3.),
                            if problem.error {
                                colors.danger
                            } else {
                                colors.warning
                            },
                        );
                    }
                    if focused && cursor >= *start && cursor <= end {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(
                                    origin.x + line.x_for_index(cursor - start),
                                    origin.y + px(1.),
                                ),
                                size(px(1.5), px(ROW - 2.)),
                            ),
                            rgb(colors.focus),
                        ));
                    }
                }
            },
        );
        for (row, line) in paint.numbers.iter().enumerate() {
            let number = (paint.first_row + row + 1) as u32;
            if let Some(problem) = diagnostics.iter().find(|d| d.line == number) {
                window.paint_quad(
                    fill(
                        Bounds::new(
                            point(bounds.left() + px(5.), row_top(row) + px(ROW / 2. - 3.)),
                            size(px(6.), px(6.)),
                        ),
                        rgb(if problem.error {
                            colors.danger
                        } else {
                            colors.warning
                        }),
                    )
                    .corner_radii(px(3.)),
                );
            }
            let _ = line.paint(
                point(bounds.left() + px(8.), row_top(row)),
                px(ROW),
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + px(GUTTER - 1.), bounds.top()),
                size(px(1.), bounds.size.height),
            ),
            rgb(colors.hairline),
        ));
        paint_minimap(paint, &diagnostics, colors, bounds, window);
        self.editor.update(cx, |editor, _| {
            editor.lines = std::mem::take(&mut paint.lines);
        });
    }
}

/// The code overview on the right edge: every line as thin colored dashes,
/// the visible rows as a lighter window, problem lines marked on the edge.
fn paint_minimap(
    paint: &CodePaint,
    diagnostics: &[ShaderDiagnostic],
    colors: Colors,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let left = bounds.right() - px(MINIMAP);
    let area = Bounds::new(
        point(left, bounds.top()),
        size(px(MINIMAP), bounds.size.height),
    );
    window.paint_quad(fill(area, rgb(colors.surface)));
    window.paint_quad(fill(
        Bounds::new(area.origin, size(px(1.), area.size.height)),
        rgb(colors.hairline),
    ));
    let top = bounds.top() + px(SP_TOP);
    let char_w = 1.2;
    window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
        // The visible window.
        let first = paint.first_row as f32;
        let shown = (paint.visible_rows.min(paint.total_rows.max(1))) as f32;
        window.paint_quad(
            fill(
                Bounds::new(
                    point(left + px(3.), top + px(first * MINIMAP_ROW - 2.)),
                    size(px(MINIMAP - 6.), px(shown * MINIMAP_ROW + 4.)),
                ),
                crate::ui::tokens::tint(colors.text, 0.05),
            )
            .border_widths(px(1.))
            .border_color(rgb(colors.border))
            .corner_radii(px(3.)),
        );
        for &(row, column, len, color) in &paint.overview {
            let y = top + px(row as f32 * MINIMAP_ROW);
            let x = left + px(8. + column as f32 * char_w);
            window.paint_quad(fill(
                Bounds::new(
                    point(x, y),
                    size(px((len as f32 * char_w).max(1.)), px(MINIMAP_ROW - 1.)),
                ),
                crate::ui::tokens::tint(color, 0.7),
            ));
        }
        for problem in diagnostics {
            let y = top + px((problem.line.max(1) - 1) as f32 * MINIMAP_ROW);
            let ink = if problem.error {
                colors.danger
            } else {
                colors.warning
            };
            window.paint_quad(fill(
                Bounds::new(
                    point(left + px(3.), y - px(1.)),
                    size(px(MINIMAP - 6.), px(MINIMAP_ROW + 1.)),
                ),
                crate::ui::tokens::tint(ink, 0.22),
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(area.right() - px(4.), y - px(1.)),
                    size(px(3.), px(MINIMAP_ROW + 1.)),
                ),
                rgb(ink),
            ));
        }
    });
}

/// Space between a line and the problem message after it.
const NOTE_GAP: f32 = 28.0;

/// Space above the first minimap line.
const SP_TOP: f32 = 6.0;

/// A wavy underline from `x0` to `x1` with its crest at `y`.
fn squiggle(window: &mut Window, x0: Pixels, x1: Pixels, y: Pixels, color: u32) {
    let mut path = PathBuilder::stroke(px(1.));
    path.move_to(point(x0, y));
    let mut x = x0;
    let mut up = true;
    while x < x1 {
        x = (x + px(2.)).min(x1);
        path.line_to(point(x, if up { y + px(2.) } else { y }));
        up = !up;
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(color));
    }
}

impl Render for CodeEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("shader-code-input")
            .size_full()
            .overflow_hidden()
            .bg(rgb(self.colors.sunken))
            .font_family(if cfg!(target_os = "macos") {
                "Menlo"
            } else if cfg!(target_os = "windows") {
                "Consolas"
            } else {
                // Linux, and the browser, which bundles it (`ui::assets`).
                "DejaVu Sans Mono"
            })
            .text_size(px(FONT))
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, w, cx| {
                    w.focus(&s.focus, cx);
                    // A press on the overview scrolls there.
                    if let Some(bounds) = s.bounds
                        && e.position.x >= bounds.right() - px(MINIMAP)
                    {
                        let y: f32 = (e.position.y - bounds.top() - px(SP_TOP)).into();
                        let line = (y / MINIMAP_ROW).max(0.) as usize;
                        let max = s.last_row();
                        s.scroll_to_row(line.saturating_sub(s.visible_rows() / 2).min(max));
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    let index = s.mouse_index(e.position);
                    s.move_to(index, e.modifiers.shift, cx);
                    s.selecting = true;
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                if s.selecting {
                    let i = s.mouse_index(e.position);
                    s.move_to(i, true, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, _, _| s.selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, _, _| s.selecting = false),
            )
            .on_scroll(cx.listener(|s, e: &ScrollEvent, _, cx| {
                s.scroll_by(e.delta.pixel_delta(px(ROW)), cx);
                cx.stop_propagation();
            }))
            .child(CodeElement {
                editor: cx.entity(),
            })
    }
}

#[cfg(test)]
mod input_tests;

#[cfg(test)]
mod tests {
    use super::{Token, tokenize};

    #[test]
    fn tokens_cover_wgsl_classes() {
        let line = "let n = ss_noise(input.generated, 4.0); // tint";
        let classes: Vec<_> = tokenize(line)
            .into_iter()
            .filter(|(_, token)| *token != Token::Plain)
            .map(|(range, token)| (&line[range], token))
            .collect();
        assert_eq!(
            classes,
            vec![
                ("let", Token::Keyword),
                ("ss_noise", Token::Library),
                ("input", Token::Contract),
                ("4.0", Token::Number),
                ("// tint", Token::Comment),
            ]
        );
        let directive = "// @ui float s 0..1 = 1";
        let classes: Vec<_> = tokenize(directive)
            .into_iter()
            .filter(|(_, token)| *token != Token::Plain)
            .map(|(range, token)| (&directive[range], token))
            .collect();
        assert_eq!(
            classes,
            vec![
                ("// ", Token::Comment),
                ("@ui", Token::Annotation),
                ("float", Token::Type),
                ("0", Token::Number),
                ("1", Token::Number),
                ("1", Token::Number),
            ]
        );
        assert_eq!(tokenize("vec3<f32>(1e-3)")[0].1, Token::Type);
        assert_eq!(tokenize("mix(a, b, t)")[0].1, Token::Builtin);
    }

    #[test]
    fn brackets_match_across_nesting_and_skip_comments() {
        use super::bracket_pair;
        let text = "f(a, (b), c) // (";
        assert_eq!(bracket_pair(text, 2), Some((1, 11)));
        assert_eq!(bracket_pair(text, 12), Some((1, 11)));
        assert_eq!(bracket_pair(text, 6), Some((5, 7)));
        assert_eq!(bracket_pair(text, 17), None);
        assert_eq!(bracket_pair("let x = 1;", 3), None);
    }
}
