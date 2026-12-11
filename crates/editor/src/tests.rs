//! Host tests for the buffer, colouring and diagnostic paths.

use super::*;
use alloc::string::ToString;

fn sample() -> Buffer {
    Buffer::from_text("取 「/apps/数学库.爻文」 之 书 为 数学 。\n定 序号 为 零 。\n")
}

#[test]
fn loads_lines_and_drops_the_final_newline() {
    let buffer = sample();
    assert_eq!(buffer.line_count(), 2);
    assert_eq!(buffer.line(0), "取 「/apps/数学库.爻文」 之 书 为 数学 。");
    assert_eq!(buffer.line(1), "定 序号 为 零 。");
    assert_eq!(buffer.cursor(), Position { line: 0, column: 0 });
    assert!(!buffer.modified());
}

#[test]
fn text_round_trips_through_the_buffer() {
    let source = "定 甲 为 一 。\n\n言 「乙」 。\n";
    let buffer = Buffer::from_text(source);
    assert_eq!(buffer.line_count(), 3);
    assert_eq!(buffer.text(), source);
}

#[test]
fn typing_moves_the_caret_one_codepoint_at_a_time() {
    let mut buffer = Buffer::new();
    buffer.insert_text("定 序号");
    assert_eq!(buffer.cursor(), Position { line: 0, column: 4 });
    buffer.move_home();
    buffer.insert_char('言');
    assert_eq!(buffer.line(0), "言定 序号");
    assert_eq!(buffer.cursor(), Position { line: 0, column: 1 });
    buffer.move_left();
    assert_eq!(buffer.cursor(), Position { line: 0, column: 0 });
    buffer.move_left();
    assert_eq!(buffer.cursor(), Position { line: 0, column: 0 });
    buffer.move_end();
    assert_eq!(buffer.cursor(), Position { line: 0, column: 5 });
}

#[test]
fn newline_copies_the_current_indentation() {
    let mut buffer = Buffer::from_text("  改 总计 为 一 。\n");
    buffer.move_end();
    buffer.newline();
    assert_eq!(buffer.line_count(), 2);
    assert_eq!(buffer.line(1), "  ");
    assert_eq!(buffer.cursor(), Position { line: 1, column: 2 });
}

#[test]
fn backspace_joins_the_previous_line() {
    let mut buffer = Buffer::from_text("甲\n乙\n");
    buffer.move_down();
    buffer.move_home();
    assert!(buffer.backspace());
    assert_eq!(buffer.line_count(), 1);
    assert_eq!(buffer.line(0), "甲乙");
    assert_eq!(buffer.cursor(), Position { line: 0, column: 1 });
    // At the very start there is nothing left to delete.
    buffer.move_home();
    assert!(!buffer.backspace());
}

#[test]
fn delete_joins_the_next_line() {
    let mut buffer = Buffer::from_text("甲\n乙\n");
    buffer.move_end();
    assert!(buffer.delete());
    assert_eq!(buffer.line(0), "甲乙");
    assert_eq!(buffer.cursor(), Position { line: 0, column: 1 });
    buffer.move_end();
    assert!(!buffer.delete());
}

#[test]
fn undo_and_redo_restore_text_and_caret() {
    let mut buffer = Buffer::new();
    buffer.insert_text("定 甲 为 一 。");
    buffer.newline();
    buffer.insert_text("言 「好」 。");
    assert_eq!(buffer.line_count(), 2);
    assert!(buffer.undo());
    assert_eq!(buffer.line_count(), 2);
    assert_eq!(buffer.line(1), "");
    assert!(buffer.undo());
    assert_eq!(buffer.line_count(), 1);
    assert_eq!(buffer.line(0), "定 甲 为 一 。");
    assert!(buffer.undo());
    assert_eq!(buffer.line(0), "");
    assert!(!buffer.undo());
    assert!(buffer.redo());
    assert_eq!(buffer.line(0), "定 甲 为 一 。");
    assert!(buffer.redo());
    assert_eq!(buffer.line_count(), 2);
    assert_eq!(buffer.line(1), "");
    assert!(buffer.redo());
    assert_eq!(buffer.line(1), "言 「好」 。");
    assert!(!buffer.redo());
    assert_eq!(buffer.undos(), 3);
    assert_eq!(buffer.redos(), 3);
}

#[test]
fn tab_advances_to_the_next_stop() {
    let mut buffer = Buffer::new();
    buffer.insert_char('甲');
    buffer.tab();
    assert_eq!(buffer.line(0), "甲 ");
    buffer.tab();
    assert_eq!(buffer.line(0), "甲   ");
    assert_eq!(buffer.cursor().column, 4);
}

#[test]
fn scrolling_follows_the_caret() {
    let mut buffer = Buffer::new();
    for _ in 0..30 {
        buffer.newline();
    }
    assert_eq!(buffer.line_count(), 31);
    buffer.move_up();
    buffer.page_up(12);
    assert_eq!(buffer.cursor().line, 17);
    buffer.scroll_into_view(5);
    assert_eq!(buffer.scroll(), 13);
    buffer.move_home();
    buffer.page_down(99);
    assert_eq!(buffer.cursor().line, 30);
    buffer.scroll_into_view(5);
    assert_eq!(buffer.scroll(), 26);
}

#[test]
fn spans_classify_the_language() {
    let set = spans("言 「总计 」 加 以 总计 问 转文 。");
    let spans: alloc::vec::Vec<Span> = set.iter().copied().collect();
    assert_eq!(
        spans.as_slice(),
        &[
            Span { start: 0, len: 1, class: Class::Keyword },
            Span { start: 2, len: 5, class: Class::Text },
            Span { start: 8, len: 1, class: Class::Keyword },
            Span { start: 10, len: 1, class: Class::Keyword },
            Span { start: 12, len: 2, class: Class::Name },
            Span { start: 15, len: 1, class: Class::Keyword },
            Span { start: 17, len: 2, class: Class::Name },
            Span { start: 20, len: 1, class: Class::Punctuation },
        ]
    );
}

#[test]
fn spans_mark_remarks_and_numerals() {
    let set = spans("（备注）定 甲 为 三 。");
    let spans: alloc::vec::Vec<Span> = set.iter().copied().collect();
    assert_eq!(
        spans.as_slice(),
        &[
            Span { start: 0, len: 4, class: Class::Remark },
            Span { start: 4, len: 1, class: Class::Keyword },
            Span { start: 6, len: 1, class: Class::Name },
            Span { start: 8, len: 1, class: Class::Keyword },
            Span { start: 10, len: 1, class: Class::Numeral },
            Span { start: 12, len: 1, class: Class::Punctuation },
        ]
    );
}

#[test]
fn diagnostics_keep_one_based_positions() {
    let mut buffer = sample();
    assert!(buffer.diagnostic().is_none());
    buffer.set_diagnostic(Some(Diagnostic::new(2, 3, "语法不成立".to_string())));
    let diagnostic = buffer.diagnostic().expect("diagnostic stored");
    assert_eq!(diagnostic.line, 2);
    assert_eq!(diagnostic.column, 3);
    assert_eq!(diagnostic.line_index(), Some(1));
    assert_eq!(Diagnostic::new(0, 0, String::new()).line_index(), None);
    buffer.set_diagnostic(None);
    assert!(buffer.diagnostic().is_none());
}

#[test]
fn coverage_reports_missing_glyphs() {
    let buffer = Buffer::from_text("定 甲 为 一 。\n");
    assert!(!buffer.covered_by(|character| character.is_ascii()));
    assert!(buffer.covered_by(|_| true));
    assert!(!buffer.covered_by(|character| character != '甲'));
}
