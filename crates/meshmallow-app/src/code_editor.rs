//! Native multiline WGSL editor for the Code tab: UTF-8 selections, IME
//! input, clipboard, local undo/redo, scrolling, syntax colors and inline
//! diagnostics. Document history is touched only when code is applied.
use crate::theme::Colors;
use gpui::{prelude::*, *};
use meshmallow_render::ShaderDiagnostic;
use std::ops::Range;

const ROW: f32 = 18.0;
const FONT: f32 = 12.0;
const GUTTER: f32 = 46.0;
#[derive(Clone)]
struct Snapshot {
    text: String,
    cursor: usize,
    anchor: usize,
}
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
    scroll: usize,
    scroll_x: Pixels,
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
            scroll: 0,
            scroll_x: px(0.),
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
        self.scroll = 0;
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
        self.scroll = 0;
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
    fn replace(&mut self, range: Range<usize>, value: &str, cx: &mut Context<Self>) {
        let value = value
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', "    ");
        if value.contains('\0')
            || self.text.len() - range.len() + value.len() > meshmallow_core::MAX_SHADER_BYTES
        {
            return;
        }
        if self.text[range.clone()] == value {
            return;
        }
        self.undo.push(self.snapshot());
        if self.undo.len() > 64 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.text.replace_range(range.clone(), &value);
        self.cursor = range.start + value.len();
        self.anchor = self.cursor;
        self.marked = None;
        self.reveal();
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }
    fn reveal(&mut self) {
        let line = self.text[..self.cursor]
            .bytes()
            .filter(|b| *b == b'\n')
            .count();
        self.scroll = self
            .scroll
            .min(line)
            .max(line.saturating_sub(self.visible_rows().saturating_sub(2)));
        // The next prepaint adjusts horizontal scrolling using shaped glyphs.
    }
    fn move_to(&mut self, offset: usize, select: bool, cx: &mut Context<Self>) {
        self.cursor = offset.min(self.text.len());
        if !select {
            self.anchor = self.cursor;
        }
        self.marked = None;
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
    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }
    fn next(&self) -> usize {
        self.text[self.cursor..]
            .chars()
            .next()
            .map_or(self.text.len(), |c| self.cursor + c.len_utf8())
    }
    fn vertical(&self, down: bool) -> usize {
        let start = self.line_start();
        let col = self.text[start..self.cursor].chars().count();
        let target = if down {
            (self.line_end() + 1).min(self.text.len())
        } else if start == 0 {
            0
        } else {
            self.text[..start - 1].rfind('\n').map_or(0, |i| i + 1)
        };
        let line = self.text[target..].split('\n').next().unwrap_or("");
        target + line.char_indices().nth(col).map_or(line.len(), |(i, _)| i)
    }
    /// Toggle `// ` at the start of every selected line.
    fn toggle_comment(&mut self, cx: &mut Context<Self>) {
        let range = self.range();
        let start = self.text[..range.start].rfind('\n').map_or(0, |n| n + 1);
        let end = self.text[range.end..]
            .find('\n')
            .map_or(self.text.len(), |n| range.end + n);
        let block = &self.text[start..end];
        let commented = block
            .lines()
            .filter(|line| !line.trim().is_empty())
            .all(|line| line.trim_start().starts_with("//"));
        let lines: Vec<String> = block
            .split('\n')
            .map(|line| {
                if commented {
                    let indent = line.len() - line.trim_start().len();
                    let rest = &line[indent..];
                    let rest = rest
                        .strip_prefix("// ")
                        .or_else(|| rest.strip_prefix("//"))
                        .unwrap_or(rest);
                    format!("{}{rest}", &line[..indent])
                } else if line.trim().is_empty() {
                    line.to_string()
                } else {
                    format!("// {line}")
                }
            })
            .collect();
        self.replace(start..end, &lines.join("\n"), cx);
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
            "tab" => self.replace(range, "    ", cx),
            "backspace" => self.replace(
                if range.is_empty() {
                    self.previous()..self.cursor
                } else {
                    range
                },
                "",
                cx,
            ),
            "delete" => self.replace(
                if range.is_empty() {
                    self.cursor..self.next()
                } else {
                    range
                },
                "",
                cx,
            ),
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
        let y: f32 = (point.y - bounds.top()).into();
        let row = ((y / ROW).floor().max(0.) as usize).min(self.lines.len().saturating_sub(1));
        self.lines
            .get(row)
            .map_or(self.text.len(), |(start, line)| {
                start
                    + line.closest_index_for_x(point.x - bounds.left() - px(GUTTER) + self.scroll_x)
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
        self.replace(r, text, cx);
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
        let start = r.start;
        self.replace(r, text, cx);
        if !text.is_empty() && self.cursor >= start {
            self.marked = Some(start..self.cursor);
        }
        if let Some(selection) = selection {
            let base = self.utf16(start);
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
                        bounds.left() + px(GUTTER) + line.x_for_index(index - start)
                            - self.scroll_x,
                        bounds.top() + px(row as f32 * ROW),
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
    Annotation,
    Keyword,
    Type,
    Number,
    Function,
    Library,
    Contract,
}

const KEYWORDS: &[&str] = &[
    "let", "var", "const", "fn", "if", "else", "for", "loop", "while", "return", "break",
    "continue", "switch", "case", "default", "true", "false", "struct", "discard", "select",
];
const TYPES: &[&str] = &[
    "f32", "i32", "u32", "bool", "vec2", "vec3", "vec4", "vec2f", "vec3f", "vec4f", "vec2i",
    "vec3i", "vec4i", "vec2u", "vec3u", "vec4u", "mat2x2", "mat3x3", "mat4x4", "array",
];

/// Split one line into colored spans. Block comments are not tracked across
/// lines; custom surface bodies use line comments.
fn tokenize(line: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let token = if line[i..]
                .trim_start_matches('/')
                .trim_start()
                .starts_with("@ui")
            {
                Token::Annotation
            } else {
                Token::Comment
            };
            spans.push((i..bytes.len(), token));
            break;
        }
        if c.is_ascii_digit() || (c == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'.'
                    || ((bytes[i] == b'-' || bytes[i] == b'+')
                        && matches!(bytes[i - 1], b'e' | b'E')))
            {
                i += 1;
            }
            spans.push((start..i, Token::Number));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let after = line[i..].trim_start();
            let token = if KEYWORDS.contains(&word) {
                Token::Keyword
            } else if TYPES.contains(&word) {
                Token::Type
            } else if word == "surface" || word == "input" {
                Token::Contract
            } else if word.starts_with("mm_") {
                Token::Library
            } else if after.starts_with('(') || after.starts_with('<') {
                Token::Function
            } else {
                Token::Plain
            };
            spans.push((start..i, token));
            continue;
        }
        let start = i;
        i += line[i..].chars().next().map_or(1, char::len_utf8);
        spans.push((start..i, Token::Plain));
    }
    spans
}

fn token_color(colors: &Colors, token: Token) -> u32 {
    // Hues echo the node editor's socket colors; light themes use deeper
    // tones of the same hues for contrast on light wells.
    let dark = colors.dark;
    match token {
        Token::Plain => colors.text,
        Token::Comment => colors.text_faint,
        Token::Annotation => {
            if dark {
                0x5fb0a0
            } else {
                0x2f7d6f
            }
        }
        Token::Keyword => {
            if dark {
                0xf2757a
            } else {
                0xc2404a
            }
        }
        Token::Type => {
            if dark {
                0x5f9ff5
            } else {
                0x2463b8
            }
        }
        Token::Number => {
            if dark {
                0xe3c35a
            } else {
                0x8a6a00
            }
        }
        Token::Function => colors.text,
        Token::Library => {
            if dark {
                0x6fd39a
            } else {
                0x1f7a46
            }
        }
        Token::Contract => {
            if dark {
                0xc98b5e
            } else {
                0x9a5520
            }
        }
    }
}

struct CodeElement {
    editor: Entity<CodeEditor>,
}
struct CodePaint {
    lines: Vec<(usize, ShapedLine)>,
    numbers: Vec<ShapedLine>,
    first_row: usize,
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
        let rows = ((f32::from(bounds.size.height) / ROW).ceil() as usize).max(1);
        let editor = self.editor.read(cx);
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
        let mut scroll_x = editor.scroll_x;
        let first_row = editor.scroll;
        let cursor_line = editor.text[..editor.cursor].matches('\n').count();
        for (row, text) in editor.text.split('\n').enumerate() {
            if row >= editor.scroll && lines.len() < rows {
                let runs: Vec<TextRun> = if text.is_empty() {
                    vec![run(0, colors.text)]
                } else {
                    tokenize(text)
                        .into_iter()
                        .map(|(range, token)| run(range.len(), token_color(&colors, token)))
                        .collect()
                };
                let line = shape(window, text.into(), runs);
                if editor.cursor >= offset && editor.cursor <= offset + text.len() {
                    let x = line.x_for_index(editor.cursor - offset);
                    let width = (bounds.size.width - px(GUTTER + 12.)).max(px(20.));
                    scroll_x = scroll_x.min(x).max(x - width).max(px(0.));
                }
                lines.push((offset, line));
                let number = (row + 1) as u32;
                let ink = if errors.contains(&number) {
                    colors.danger
                } else if row == cursor_line {
                    colors.text_muted
                } else {
                    colors.text_faint
                };
                let label = format!("{number:>4}");
                numbers.push(shape(window, label.clone(), vec![run(label.len(), ink)]));
            }
            offset += text.len() + 1;
        }
        self.editor.update(cx, |editor, _| {
            editor.scroll_x = scroll_x;
            editor.bounds = Some(bounds);
        });
        CodePaint {
            lines,
            numbers,
            first_row,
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
                (bounds.size.width - px(GUTTER)).max(px(0.)),
                bounds.size.height,
            ),
        );
        let row_top = |row: usize| bounds.top() + px(row as f32 * ROW);
        // Current line and problem lines tint the full width.
        for (row, (start, line)) in paint.lines.iter().enumerate() {
            let end = start + line.text.len();
            let number = (paint.first_row + row + 1) as u32;
            let problem = diagnostics.iter().find(|d| d.line == number);
            let fill_color = match problem {
                Some(d) if d.error => Some(crate::ui::tokens::tint(colors.danger, 0.10)),
                Some(_) => Some(crate::ui::tokens::tint(colors.warning, 0.08)),
                None if focused && cursor >= *start && cursor <= end && range.is_empty() => {
                    Some(crate::ui::tokens::tint(colors.text, 0.04))
                }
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
                    let origin = point(text_bounds.left() + px(4.) - scroll_x, row_top(row));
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
                    let _ = line.paint(origin, px(ROW), TextAlign::Left, None, window, cx);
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
        self.editor.update(cx, |editor, _| {
            editor.lines = std::mem::take(&mut paint.lines);
        });
    }
}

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
                let delta: f32 = e.delta.pixel_delta(px(ROW)).y.into();
                let max = s.text.lines().count().saturating_sub(1);
                s.scroll =
                    (s.scroll as i64 - (delta / ROW).round() as i64).clamp(0, max as i64) as usize;
                cx.notify();
                cx.stop_propagation();
            }))
            .child(CodeElement {
                editor: cx.entity(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Token, tokenize};

    #[test]
    fn tokens_cover_wgsl_classes() {
        let line = "let n = mm_noise(input.generated, 4.0); // tint";
        let classes: Vec<_> = tokenize(line)
            .into_iter()
            .filter(|(_, token)| *token != Token::Plain)
            .map(|(range, token)| (&line[range], token))
            .collect();
        assert_eq!(
            classes,
            vec![
                ("let", Token::Keyword),
                ("mm_noise", Token::Library),
                ("input", Token::Contract),
                ("4.0", Token::Number),
                ("// tint", Token::Comment),
            ]
        );
        assert_eq!(tokenize("// @ui float s 0..1 = 1")[0].1, Token::Annotation);
        assert_eq!(tokenize("vec3<f32>(1e-3)")[0].1, Token::Type);
    }
}
