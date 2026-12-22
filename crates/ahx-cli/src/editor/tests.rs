use super::{layout::wrap, segment::Pastes, *};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const NONE: KeyModifiers = KeyModifiers::NONE;

fn press(editor: &mut Editor, code: KeyCode, modifiers: KeyModifiers) -> Outcome {
    editor.handle(KeyEvent::new(code, modifiers))
}

fn ctrl(editor: &mut Editor, c: char) {
    press(editor, KeyCode::Char(c), CTRL);
}

fn typed(text: &str) -> Editor {
    let mut editor = Editor {
        width: 80,
        page: 5,
        ..Editor::default()
    };
    for c in text.chars() {
        match c {
            '\n' => press(&mut editor, KeyCode::Char('j'), CTRL),
            c => press(&mut editor, KeyCode::Char(c), NONE),
        };
    }
    editor
}

/// 用 `|` 标出光标位置。
fn marked(editor: &Editor) -> String {
    let Cursor { line, column } = editor.content.cursor;
    let mut lines = editor.content.lines.clone();
    lines[line].insert(column, '|');
    lines.join("\n")
}

#[test]
fn wraps_like_pi() {
    let cases: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/pi_editor_wrap.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let text = case["text"].as_str().unwrap();
        let width = usize::try_from(case["width"].as_u64().unwrap()).unwrap();
        let rows: Vec<&str> = wrap(text, width, &Pastes::new())
            .into_iter()
            .map(|(start, end)| &text[start..end])
            .collect();
        assert_eq!(serde_json::json!(rows), case["rows"], "{text:?} @ {width}");
    }
}

#[test]
fn a_character_wider_than_the_box_still_gets_a_row() {
    assert_eq!(wrap("中a", 1, &Pastes::new()), [(0, 3), (3, 4)]);
}

#[test]
fn moves_by_grapheme_and_across_lines() {
    let mut editor = typed("ab\n中👨‍👩‍👧");
    press(&mut editor, KeyCode::Left, NONE);
    assert_eq!(marked(&editor), "ab\n中|👨‍👩‍👧");
    press(&mut editor, KeyCode::Left, NONE);
    press(&mut editor, KeyCode::Left, NONE);
    assert_eq!(marked(&editor), "ab|\n中👨‍👩‍👧");
    ctrl(&mut editor, 'f');
    assert_eq!(marked(&editor), "ab\n|中👨‍👩‍👧");
    ctrl(&mut editor, 'e');
    press(&mut editor, KeyCode::Backspace, NONE);
    assert_eq!(marked(&editor), "ab\n中|");
}

#[test]
fn word_movement_stops_at_words_and_punctuation() {
    let mut editor = typed("foo.bar  baz-- 中文");
    let mut stops = Vec::new();
    for _ in 0..7 {
        press(&mut editor, KeyCode::Left, ALT);
        stops.push(marked(&editor));
    }
    assert_eq!(
        stops,
        [
            "foo.bar  baz-- 中|文",
            "foo.bar  baz-- |中文",
            "foo.bar  baz|-- 中文",
            "foo.bar  |baz-- 中文",
            "foo.|bar  baz-- 中文",
            "foo|.bar  baz-- 中文",
            "|foo.bar  baz-- 中文",
        ]
    );
    press(&mut editor, KeyCode::Char('f'), ALT);
    assert_eq!(marked(&editor), "foo|.bar  baz-- 中文");
}

#[test]
fn kills_accumulate_and_yank_cycles_through_older_ones() {
    let mut editor = typed("one two three");
    ctrl(&mut editor, 'w');
    ctrl(&mut editor, 'w');
    assert_eq!(marked(&editor), "one |");
    ctrl(&mut editor, 'u');
    assert_eq!(marked(&editor), "|");
    ctrl(&mut editor, 'y');
    assert_eq!(marked(&editor), "one two three|");

    press(&mut editor, KeyCode::Char('!'), NONE);
    ctrl(&mut editor, 'a');
    ctrl(&mut editor, 'k');
    ctrl(&mut editor, 'y');
    assert_eq!(marked(&editor), "one two three!|");
    press(&mut editor, KeyCode::Char('y'), ALT);
    assert_eq!(marked(&editor), "one two three|");
    press(&mut editor, KeyCode::Char('y'), ALT);
    assert_eq!(marked(&editor), "one two three!|");
}

#[test]
fn killing_at_a_line_edge_joins_the_lines() {
    let mut editor = typed("a\nb");
    ctrl(&mut editor, 'a');
    ctrl(&mut editor, 'u');
    assert_eq!(marked(&editor), "a|b");
    ctrl(&mut editor, 'y');
    assert_eq!(marked(&editor), "a\n|b");
    press(&mut editor, KeyCode::Up, NONE);
    ctrl(&mut editor, 'e');
    ctrl(&mut editor, 'k');
    assert_eq!(marked(&editor), "a|b");
    press(&mut editor, KeyCode::Char('d'), CTRL);
    assert_eq!(marked(&editor), "a|");
}

#[test]
fn undo_goes_back_a_word_at_a_time() {
    let mut editor = typed("hello world");
    ctrl(&mut editor, '-');
    assert_eq!(marked(&editor), "hello|");
    ctrl(&mut editor, '7');
    assert_eq!(marked(&editor), "|");
    ctrl(&mut editor, '-');
    assert_eq!(marked(&editor), "|");
}

#[test]
fn up_and_down_browse_history_and_keep_the_draft() {
    let mut editor = typed("draft");
    editor.remember("first");
    editor.remember("second\nline");
    editor.remember("first");
    press(&mut editor, KeyCode::Up, NONE);
    assert_eq!(marked(&editor), "|draft");
    press(&mut editor, KeyCode::Up, NONE);
    assert_eq!(marked(&editor), "|first");
    press(&mut editor, KeyCode::Up, NONE);
    assert_eq!(marked(&editor), "|second\nline");
    press(&mut editor, KeyCode::Up, NONE);
    assert_eq!(marked(&editor), "|second\nline");
    press(&mut editor, KeyCode::Down, NONE);
    assert_eq!(marked(&editor), "second\n|line");
    press(&mut editor, KeyCode::Down, NONE);
    assert_eq!(marked(&editor), "first|");
    press(&mut editor, KeyCode::Down, NONE);
    assert_eq!(marked(&editor), "|draft");
}

#[test]
fn vertical_movement_remembers_the_column() {
    let mut editor = typed("long line\nab\n中文中文中");
    press(&mut editor, KeyCode::Up, NONE);
    press(&mut editor, KeyCode::Up, NONE);
    assert_eq!(marked(&editor), "long line|\nab\n中文中文中");
    press(&mut editor, KeyCode::Down, NONE);
    assert_eq!(marked(&editor), "long line\nab|\n中文中文中");
    press(&mut editor, KeyCode::Down, NONE);
    assert_eq!(marked(&editor), "long line\nab\n中文中文中|");
}

#[test]
fn vertical_movement_follows_wrapped_rows() {
    let mut editor = typed("abcdefghij");
    editor.width = 4;
    press(&mut editor, KeyCode::Up, NONE);
    assert_eq!(marked(&editor), "abcdef|ghij");
    press(&mut editor, KeyCode::Up, NONE);
    assert_eq!(marked(&editor), "ab|cdefghij");
    press(&mut editor, KeyCode::Up, NONE);
    assert_eq!(marked(&editor), "|abcdefghij");
}

#[test]
fn large_pastes_become_markers() {
    let mut editor = typed("see ");
    let long = "line\n".repeat(11);
    editor.paste(&long);
    editor.paste(&"x".repeat(1001));
    assert_eq!(
        editor.text(),
        "see [paste #1 +12 lines][paste #2 1001 chars]"
    );
    assert_eq!(editor.expanded(), format!("see {long}{}", "x".repeat(1001)));

    press(&mut editor, KeyCode::Left, NONE);
    assert_eq!(
        marked(&editor),
        "see [paste #1 +12 lines]|[paste #2 1001 chars]"
    );
    press(&mut editor, KeyCode::Backspace, NONE);
    assert_eq!(marked(&editor), "see |[paste #1 1001 chars]");
    assert_eq!(editor.expanded(), format!("see {}", "x".repeat(1001)));
    ctrl(&mut editor, '-');
    assert_eq!(editor.expanded(), format!("see {long}{}", "x".repeat(1001)));
    assert_eq!(editor.take(), format!("see {long}{}", "x".repeat(1001)));
    assert!(editor.is_empty());
}

#[test]
fn pasting_cleans_the_text() {
    let mut editor = typed("cat");
    editor.paste("/tmp/a\r\nb\tc\u{1b}\u{7}");
    assert_eq!(editor.text(), "cat /tmp/a\nb    c");
    // 看起来像标记但没有对应内容的文字原样保留。
    let mut editor = typed("[paste #9 +3 lines]");
    assert_eq!(editor.expanded(), "[paste #9 +3 lines]");
    press(&mut editor, KeyCode::Backspace, NONE);
    assert_eq!(editor.text(), "[paste #9 +3 lines");
}

#[test]
fn enter_submits_unless_the_line_ends_with_a_backslash() {
    let mut editor = typed("one\\");
    assert_eq!(press(&mut editor, KeyCode::Enter, NONE), Outcome::Changed);
    assert_eq!(marked(&editor), "one\n|");
    let shift = KeyModifiers::SHIFT;
    assert_eq!(press(&mut editor, KeyCode::Enter, shift), Outcome::Changed);
    assert_eq!(press(&mut editor, KeyCode::Enter, NONE), Outcome::Submit);
    assert_eq!(editor.take(), "one");
}

#[test]
fn jumps_to_a_character() {
    let mut editor = typed("a(b)\nc(d)");
    press(&mut editor, KeyCode::Char(']'), CTRL | ALT);
    press(&mut editor, KeyCode::Char('b'), NONE);
    assert_eq!(marked(&editor), "a(|b)\nc(d)");
    ctrl(&mut editor, ']');
    press(&mut editor, KeyCode::Char('('), NONE);
    assert_eq!(marked(&editor), "a(b)\nc|(d)");
}

#[test]
fn the_view_scrolls_with_the_cursor() {
    let mut editor = typed("1\n2\n3\n4\n5");
    let view = editor.view(10, 3);
    assert_eq!(view.rows, ["3", "4", "5"]);
    assert_eq!((view.cursor, view.above, view.below), ((2, 1), 2, 0));
    press(&mut editor, KeyCode::PageUp, CTRL);
    let view = editor.view(10, 3);
    assert_eq!(view.rows, ["2", "3", "4"]);
    assert_eq!((view.cursor, view.above, view.below), ((0, 1), 1, 1));
    editor.click(2, 9);
    assert_eq!(marked(&editor), "1\n2\n3\n4|\n5");
}

#[test]
fn completion_replaces_the_text_before_the_cursor() {
    let mut editor = typed("/mo rest");
    for _ in 0..5 {
        press(&mut editor, KeyCode::Left, NONE);
    }
    assert_eq!(editor.before_cursor(), (0, "/mo"));
    editor.complete(3, "/model ");
    assert_eq!(marked(&editor), "/model | rest");
    ctrl(&mut editor, '-');
    assert_eq!(marked(&editor), "/mo| rest");
}
