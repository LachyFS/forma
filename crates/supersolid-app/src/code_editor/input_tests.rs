//! Typing, clicking and scrolling in the code editor, through the same
//! events a window sends it.
use super::{CodeEditor, GUTTER, INDENT, ROW, TEXT_INSET, UNDO_BYTES, UNDO_PAUSE};
use crate::theme::Theme;
use gpui::{
    Entity, EntityInputHandler, Modifiers, MouseButton, Pixels, Point, ScrollDelta, ScrollEvent,
    TestAppContext, VisualTestContext, Window, point, px,
};

fn open<'a>(
    text: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<CodeEditor>, &'a mut VisualTestContext) {
    let (editor, cx) = cx.add_window_view(|window, cx| {
        let editor = CodeEditor::new(text.into(), Theme::default().colors(), cx);
        window.focus(&editor.focus, cx);
        editor
    });
    cx.run_until_parked();
    (editor, cx)
}

/// Run `keys` with the platform's command key written as `cmd`.
fn keys(cx: &mut VisualTestContext, keys: &str) {
    let command = crate::platform_shortcut("cmd", "ctrl");
    cx.simulate_keystrokes(&keys.replace("cmd", command));
}

fn text(editor: &Entity<CodeEditor>, cx: &mut VisualTestContext) -> String {
    editor.read_with(cx, |e, _| e.text.clone())
}

fn select(editor: &Entity<CodeEditor>, anchor: usize, cursor: usize, cx: &mut VisualTestContext) {
    editor.update(cx, |e, cx| {
        e.move_to(anchor, false, cx);
        e.move_to(cursor, true, cx);
    });
}

fn selection(editor: &Entity<CodeEditor>, cx: &mut VisualTestContext) -> (usize, usize) {
    editor.read_with(cx, |e, _| (e.anchor, e.cursor))
}

type Input = fn(&mut CodeEditor, &str, &mut Window, &mut gpui::Context<CodeEditor>);
/// What an input method sends while text is composed, and to accept it.
const COMPOSE: Input = |e, text, window, cx| {
    let end = text.encode_utf16().count();
    e.replace_and_mark_text_in_range(None, text, Some(end..end), window, cx);
};
const ACCEPT: Input = |e, text, window, cx| e.replace_text_in_range(None, text, window, cx);

fn input(editor: &Entity<CodeEditor>, cx: &mut VisualTestContext, how: Input, text: &str) {
    editor.update_in(cx, |e, window, cx| how(e, text, window, cx));
}

#[gpui::test]
fn text_accepted_from_an_input_method_stays_when_typing_goes_on(cx: &mut TestAppContext) {
    let (editor, cx) = open("// ", cx);
    select(&editor, 3, 3, cx);
    input(&editor, cx, COMPOSE, "n");
    input(&editor, cx, COMPOSE, "に");
    input(&editor, cx, ACCEPT, "に");
    input(&editor, cx, COMPOSE, "h");
    input(&editor, cx, COMPOSE, "ほ");
    input(&editor, cx, ACCEPT, "ほ");
    input(&editor, cx, ACCEPT, "n");
    assert_eq!(text(&editor, cx), "// にほn");

    // Each composition is one step, however many updates it took.
    keys(cx, "cmd-z");
    assert_eq!(text(&editor, cx), "// にほ");
    keys(cx, "cmd-z");
    assert_eq!(text(&editor, cx), "// に");
    keys(cx, "cmd-z");
    assert_eq!(text(&editor, cx), "// ");
}

#[gpui::test]
fn the_composed_range_covers_the_text_whatever_the_selection(cx: &mut TestAppContext) {
    let (editor, cx) = open("", cx);
    let marked = |e: &mut CodeEditor, window: &mut Window, cx: &mut gpui::Context<CodeEditor>| {
        e.marked_text_range(window, cx)
    };
    editor.update_in(cx, |e, window, cx| {
        e.replace_and_mark_text_in_range(None, "かな", Some(0..1), window, cx);
        assert_eq!(marked(e, window, cx), Some(0..2));
        // The same text again with another part of it chosen.
        e.replace_and_mark_text_in_range(None, "かな", Some(1..2), window, cx);
        assert_eq!(marked(e, window, cx), Some(0..2));
        // Cancelled: nothing is left, not even an undo step.
        e.replace_and_mark_text_in_range(None, "", None, window, cx);
        assert_eq!(marked(e, window, cx), None);
        assert!(e.text.is_empty() && e.undo.is_empty());
    });
}

#[gpui::test]
fn tab_indents_and_shift_tab_outdents_the_selected_lines(cx: &mut TestAppContext) {
    let source = "let a = 1.0;\n  let b = 2.0;\n\nlet c = 3.0;";
    let (editor, cx) = open(source, cx);
    // From the middle of the first line into the second.
    select(&editor, 4, 20, cx);
    keys(cx, "tab");
    let indented = "    let a = 1.0;\n      let b = 2.0;\n\nlet c = 3.0;";
    assert_eq!(text(&editor, cx), indented);
    // The lines stay selected, so the opposite key undoes it.
    keys(cx, "shift-tab");
    assert_eq!(text(&editor, cx), source);
    assert_eq!(selection(&editor, cx), (0, 27));
    // A line with fewer spaces than a step loses those it has.
    keys(cx, "shift-tab");
    assert_eq!(
        text(&editor, cx),
        "let a = 1.0;\nlet b = 2.0;\n\nlet c = 3.0;"
    );
    keys(cx, "cmd-z");
    assert_eq!(text(&editor, cx), source);

    // A selection that ends where a line starts leaves that line alone.
    select(&editor, 0, 13, cx);
    keys(cx, "tab");
    assert_eq!(text(&editor, cx), format!("{INDENT}{source}"));
    keys(cx, "cmd-z");

    // Within one line Tab still types spaces, and Shift+Tab takes the
    // line's own away without moving the caret in its text.
    select(&editor, 15, 15, cx);
    keys(cx, "tab");
    assert_eq!(
        text(&editor, cx),
        "let a = 1.0;\n      let b = 2.0;\n\nlet c = 3.0;"
    );
    keys(cx, "shift-tab");
    assert_eq!(text(&editor, cx), source);
    assert_eq!(selection(&editor, cx), (15, 15));
}

#[gpui::test]
fn toggling_comments_twice_restores_every_line(cx: &mut TestAppContext) {
    let source = "a();\n  b();\nc();";
    let (editor, cx) = open(source, cx);
    select(&editor, 0, source.len(), cx);
    keys(cx, "cmd-/");
    assert_eq!(text(&editor, cx), "// a();\n//   b();\n// c();");
    keys(cx, "cmd-/");
    assert_eq!(text(&editor, cx), source);

    // Without a selection the caret stays by the same character.
    select(&editor, 9, 9, cx);
    keys(cx, "cmd-/");
    assert_eq!(text(&editor, cx), "a();\n//   b();\nc();");
    assert_eq!(selection(&editor, cx), (12, 12));
    keys(cx, "cmd-/");
    assert_eq!(selection(&editor, cx), (9, 9));
}

/// The test window's text system gives every character this advance.
const ADVANCE: f32 = 7.2;

fn at(column: f32, row: f32) -> Point<Pixels> {
    point(
        px(GUTTER + TEXT_INSET + column * ADVANCE),
        px((row + 0.5) * ROW),
    )
}

#[gpui::test]
fn a_click_lands_on_the_nearest_boundary(cx: &mut TestAppContext) {
    let (editor, cx) = open("abcdefgh\nabcdefgh", cx);
    for (column, expected) in [(0., 0), (3., 3), (3.4, 3), (3.6, 4), (8., 8), (20., 8)] {
        cx.simulate_click(at(column, 1.), Modifiers::default());
        assert_eq!(
            selection(&editor, cx),
            (9 + expected, 9 + expected),
            "{column}"
        );
    }
    // The input method's window opens at the caret.
    let caret = editor.update_in(cx, |e, window, cx| {
        let bounds = e.bounds.unwrap();
        e.bounds_for_range(3..3, bounds, window, cx).unwrap()
    });
    assert!((caret.left() - at(3., 0.).x).abs() < px(0.1));
    // Dragging selects from boundary to boundary.
    cx.simulate_mouse_down(at(2., 0.), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(at(5., 0.), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(at(5., 0.), MouseButton::Left, Modifiers::default());
    assert_eq!(selection(&editor, cx), (2, 5));
}

#[gpui::test]
fn undo_takes_back_a_run_of_typing_and_reaches_the_text_before_it(cx: &mut TestAppContext) {
    let (editor, cx) = open("surface.metallic = 1.0;", cx);
    editor.update(cx, |e, cx| e.set_text("preset", cx));
    select(&editor, 6, 6, cx);
    for _ in 0..100 {
        input(&editor, cx, ACCEPT, "x");
    }
    keys(cx, "cmd-z");
    assert_eq!(text(&editor, cx), "preset");
    keys(cx, "cmd-z");
    assert_eq!(text(&editor, cx), "surface.metallic = 1.0;");
    keys(cx, "cmd-shift-z cmd-shift-z");
    assert_eq!(text(&editor, cx).len(), 106);
}

#[gpui::test]
fn a_caret_move_a_new_line_and_a_pause_start_a_new_undo_step(cx: &mut TestAppContext) {
    let (editor, cx) = open("", cx);
    let undo = |cx: &mut VisualTestContext| {
        keys(cx, "cmd-z");
        text(&editor, cx)
    };
    for typed in ["a", "b"] {
        input(&editor, cx, ACCEPT, typed);
    }
    keys(cx, "enter");
    for typed in ["c", "d"] {
        input(&editor, cx, ACCEPT, typed);
    }
    keys(cx, "backspace backspace");
    assert_eq!(undo(cx), "ab\ncd", "deleting is a run of its own");
    assert_eq!(undo(cx), "ab\n");
    assert_eq!(undo(cx), "ab");
    keys(cx, "left");
    input(&editor, cx, ACCEPT, "c");
    assert_eq!(text(&editor, cx), "acb");
    assert_eq!(undo(cx), "ab");
    keys(cx, "end");
    input(&editor, cx, ACCEPT, "c");
    editor.update(cx, |e, _| {
        let run = e.run.as_mut().unwrap();
        run.2 = run.2.checked_sub(UNDO_PAUSE).unwrap();
    });
    input(&editor, cx, ACCEPT, "d");
    assert_eq!(undo(cx), "abc");
}

#[gpui::test]
fn undo_steps_are_bounded_by_their_size(cx: &mut TestAppContext) {
    let (editor, cx) = open("", cx);
    let step = "x".repeat(60_000);
    editor.update(cx, |e, cx| {
        for index in 0..300 {
            e.set_text(&format!("{step}{index}"), cx);
        }
        let bytes: usize = e.undo.iter().map(|step| step.text.len()).sum();
        assert!(bytes <= UNDO_BYTES);
        assert!(e.undo.len() > 100);
        assert!(e.undo.last().unwrap().text.ends_with("298"));
    });
}

fn scroll(cx: &mut VisualTestContext, x: f32, y: f32) {
    cx.simulate_event(ScrollEvent {
        position: point(px(200.), px(100.)),
        delta: ScrollDelta::Pixels(point(px(x), px(y))),
        ..Default::default()
    });
}

#[gpui::test]
fn slow_scrolling_moves_the_code_by_every_pixel(cx: &mut TestAppContext) {
    let (editor, cx) = open(&"line\n".repeat(200), cx);
    for _ in 0..10 {
        scroll(cx, 0., -3.);
    }
    editor.read_with(cx, |e, _| assert_eq!(e.first_row(), (1, 30. - ROW)));
    // A click takes the row under the pointer, part of a row down.
    cx.simulate_click(at(0., 1.), Modifiers::default());
    let row = editor.read_with(cx, |e, _| e.text[..e.cursor].matches('\n').count());
    assert_eq!(
        row,
        3,
        "the click was at {} px of the text",
        1.5 * ROW + 30.
    );
    editor.read_with(cx, |e, _| assert_eq!(e.scroll, 30.));
    scroll(cx, 0., 500.);
    editor.read_with(cx, |e, _| assert_eq!(e.scroll, 0.));
}

#[gpui::test]
fn long_lines_scroll_sideways_and_stay_there(cx: &mut TestAppContext) {
    let long = "x".repeat(1000);
    let (editor, cx) = open(&format!("{long}\nshort"), cx);
    scroll(cx, -100., 0.);
    let scroll_x = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        editor.read_with(cx, |e, _| f32::from(e.scroll_x))
    };
    // The caret stays at the start of the line, out of view.
    assert_eq!(scroll_x(cx), 100.);
    scroll(cx, 0., -3.);
    assert_eq!(scroll_x(cx), 100.);
    // It stops once the end of the widest line shows.
    scroll(cx, -100_000., 0.);
    let end = scroll_x(cx);
    let width = editor.read_with(cx, |e, _| f32::from(super::text_width(e.bounds.unwrap())));
    assert!(end > 1000. * ADVANCE - width && end < 1000. * ADVANCE - width + 20.);
    // Moving the caret brings it back into view.
    keys(cx, "right");
    assert!(scroll_x(cx) <= ADVANCE);
    keys(cx, "end");
    assert!((scroll_x(cx) - end).abs() < 1.);
}

#[gpui::test]
fn the_caret_steps_over_whole_characters(cx: &mut TestAppContext) {
    // A woman technologist, then an e with its accent as a second code point.
    let emoji = "\u{1f469}\u{200d}\u{1f4bb}";
    let source = format!("a{emoji}e\u{301}b\nabcd");
    let (editor, cx) = open(&source, cx);
    let after_emoji = 1 + emoji.len();
    let mut stops = Vec::new();
    for _ in 0..4 {
        keys(cx, "right");
        stops.push(selection(&editor, cx).1);
    }
    assert_eq!(stops, [1, after_emoji, after_emoji + 3, after_emoji + 4]);
    // The third column is the third column on the next line too.
    keys(cx, "left down");
    assert_eq!(selection(&editor, cx).1, source.len() - 1);
    keys(cx, "up backspace");
    assert_eq!(text(&editor, cx), format!("a{emoji}b\nabcd"));
    keys(cx, "backspace");
    assert_eq!(text(&editor, cx), "ab\nabcd");
}
