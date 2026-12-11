//! Text buffer and syntax colouring for the native Yaoyan editor.
//!
//! The buffer stores one [`String`] per line and keeps the caret at a
//! codepoint position, so a Chinese source line moves one glyph per arrow key
//! instead of three bytes. Every mutation records a whole-document snapshot in
//! a bounded undo ring: documents are a few kilobytes, so copying keeps the
//! edit path small enough to audit, unlike an op log whose inverse operations
//! would each need their own test.
//!
//! The language rules used for colouring are read from the `vantheor-yaoyan`
//! crate itself ([`vantheor_yaoyan::is_keyword`], [`vantheor_yaoyan::parse_number`]),
//! so the editor cannot drift from the compiler's vocabulary.

#![no_std]

extern crate alloc;

#[cfg(test)]
extern crate std;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Columns a Tab inserts, matching one indentation level.
pub const TAB_WIDTH: usize = 2;
/// Maximum number of undo snapshots kept in the ring.
pub const MAX_UNDO: usize = 16;
/// Maximum number of colour spans reported for one line.
pub const MAX_SPANS: usize = 16;

/// Zero-based caret position, measured in codepoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

/// A compiler complaint anchored to a codepoint position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// One-based source line, matching [`vantheor_yaoyan::CompileError`].
    pub line: usize,
    /// One-based source column.
    pub column: usize,
    /// Human-readable reason produced by the compiler.
    pub message: String,
}

impl Diagnostic {
    pub fn new(line: usize, column: usize, message: String) -> Self {
        Self {
            line,
            column,
            message,
        }
    }

    /// Zero-based line index this diagnostic points at, if the compiler
    /// supplied a position at all.
    pub fn line_index(&self) -> Option<usize> {
        if self.line == 0 {
            None
        } else {
            Some(self.line - 1)
        }
    }
}

/// Colour class of one span of a source line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// A fixed word of the language.
    Keyword,
    /// A whole-word number, Chinese or ASCII.
    Numeral,
    /// Text between `「` and `」`.
    Text,
    /// A `（…）` remark.
    Remark,
    /// One of `。` `：` `、` `，`.
    Punctuation,
    /// Any other word: a name, task or field.
    Name,
}

/// One coloured run measured in codepoints from the start of the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub len: usize,
    pub class: Class,
}

const EMPTY_SPAN: Span = Span {
    start: 0,
    len: 0,
    class: Class::Name,
};

/// Fixed-capacity span list, so colouring allocates nothing per frame.
#[derive(Clone, Copy)]
pub struct SpanSet {
    spans: [Span; MAX_SPANS],
    count: usize,
}

impl SpanSet {
    fn new() -> Self {
        Self {
            spans: [EMPTY_SPAN; MAX_SPANS],
            count: 0,
        }
    }

    fn push(&mut self, start: usize, len: usize, class: Class) {
        if len == 0 || self.count == MAX_SPANS {
            return;
        }
        self.spans[self.count] = Span { start, len, class };
        self.count += 1;
    }

    pub fn iter(&self) -> impl Iterator<Item = &Span> {
        self.spans[..self.count].iter()
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn get(&self, index: usize) -> Option<&Span> {
        self.spans[..self.count].get(index)
    }
}

fn is_separator(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            '。' | '：' | '、' | '，' | '「' | '」' | '（' | '）'
        )
}

fn is_punctuation(character: char) -> bool {
    matches!(character, '。' | '：' | '、' | '，')
}

/// Classifies one source line into coloured runs.
///
/// The scan mirrors the lexer: remarks are skipped as a nested `（…）` run,
/// text runs to the closing `」`, punctuation is a single character, and every
/// other word is a keyword, a number or a name.
pub fn spans(line: &str) -> SpanSet {
    let characters: Vec<char> = line.chars().collect();
    let mut set = SpanSet::new();
    let mut index = 0;
    while index < characters.len() {
        let start = index;
        let character = characters[index];
        if character.is_whitespace() {
            index += 1;
            continue;
        }
        if character == '（' {
            let mut depth = 1;
            index += 1;
            while index < characters.len() && depth > 0 {
                match characters[index] {
                    '（' => depth += 1,
                    '）' => depth -= 1,
                    _ => {}
                }
                index += 1;
            }
            set.push(start, index - start, Class::Remark);
            continue;
        }
        if character == '「' {
            index += 1;
            while index < characters.len() && characters[index] != '」' {
                index += 1;
            }
            if index < characters.len() {
                index += 1;
            }
            set.push(start, index - start, Class::Text);
            continue;
        }
        if is_punctuation(character) {
            index += 1;
            set.push(start, 1, Class::Punctuation);
            continue;
        }
        while index < characters.len() && !is_separator(characters[index]) {
            index += 1;
        }
        // A lone closing bracket is punctuation in spirit; the compiler rejects
        // it, so colour it as such instead of pretending it is a name.
        let class = if characters[start] == '」' || characters[start] == '）' {
            Class::Punctuation
        } else {
            let word: String = characters[start..index].iter().collect();
            if vantheor_yaoyan::parse_number(&word).is_some() {
                Class::Numeral
            } else if vantheor_yaoyan::is_keyword(&word) {
                Class::Keyword
            } else {
                Class::Name
            }
        };
        set.push(start, index - start, class);
    }
    set
}

#[derive(Clone)]
struct Snapshot {
    lines: Vec<String>,
    cursor: Position,
}

/// A multi-line document with a caret, undo ring and diagnostics.
pub struct Buffer {
    lines: Vec<String>,
    cursor: Position,
    scroll: usize,
    modified: bool,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    edits: usize,
    undos: usize,
    redos: usize,
    diagnostic: Option<Diagnostic>,
}

impl Default for Buffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Buffer {
    /// Creates an empty document holding one empty line.
    pub fn new() -> Self {
        let mut lines = Vec::new();
        lines.push(String::new());
        Self {
            lines,
            cursor: Position::default(),
            scroll: 0,
            modified: false,
            undo: Vec::new(),
            redo: Vec::new(),
            edits: 0,
            undos: 0,
            redos: 0,
            diagnostic: None,
        }
    }

    /// Loads text, dropping the trailing empty line a final newline produces.
    pub fn from_text(text: &str) -> Self {
        let mut buffer = Self::new();
        buffer.lines.clear();
        for line in text.split('\n') {
            buffer.lines.push(line.trim_end_matches('\r').to_string());
        }
        if buffer.lines.len() > 1 && buffer.lines.last().is_some_and(String::is_empty) {
            buffer.lines.pop();
        }
        if buffer.lines.is_empty() {
            buffer.lines.push(String::new());
        }
        buffer.cursor = Position::default();
        buffer
    }

    /// Serialises the document, terminating every line with a newline.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            text.push_str(line);
        }
        text.push('\n');
        text
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, index: usize) -> &str {
        self.lines.get(index).map(String::as_str).unwrap_or("")
    }

    pub fn cursor(&self) -> Position {
        self.cursor
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub fn set_scroll(&mut self, scroll: usize) {
        self.scroll = scroll.min(self.lines.len().saturating_sub(1));
    }

    pub fn modified(&self) -> bool {
        self.modified
    }

    /// Called after a successful save so the title can drop its dirty marker.
    pub fn mark_saved(&mut self) {
        self.modified = false;
    }

    pub fn edits(&self) -> usize {
        self.edits
    }

    pub fn undos(&self) -> usize {
        self.undos
    }

    pub fn redos(&self) -> usize {
        self.redos
    }

    pub fn diagnostic(&self) -> Option<&Diagnostic> {
        self.diagnostic.as_ref()
    }

    pub fn set_diagnostic(&mut self, diagnostic: Option<Diagnostic>) {
        self.diagnostic = diagnostic;
    }

    pub fn cursor_line_len(&self) -> usize {
        self.lines[self.cursor.line].chars().count()
    }

    fn line_len(&self, index: usize) -> usize {
        self.lines[index].chars().count()
    }

    fn record(&mut self) {
        if self.undo.len() == MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(Snapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
        });
        self.redo.clear();
        self.edits += 1;
    }

    fn byte_of(line: &str, column: usize) -> usize {
        line.char_indices()
            .nth(column)
            .map(|(offset, _)| offset)
            .unwrap_or(line.len())
    }

    /// Inserts one character at the caret, without recording an undo snapshot.
    fn insert_raw(&mut self, character: char) {
        match character {
            '\n' => self.newline_raw(),
            '\r' => {}
            _ => {
                let line = self.cursor.line;
                let offset = Self::byte_of(&self.lines[line], self.cursor.column);
                self.lines[line].insert(offset, character);
                self.cursor.column += 1;
                self.modified = true;
            }
        }
    }

    fn newline_raw(&mut self) {
        let line = self.cursor.line;
        let offset = Self::byte_of(&self.lines[line], self.cursor.column);
        let tail = self.lines[line].split_off(offset);
        let indent: String = self.lines[line]
            .chars()
            .take_while(|character| *character == ' ' || *character == '\t')
            .collect();
        let columns = indent.chars().count();
        let mut next = indent;
        next.push_str(&tail);
        self.lines.insert(line + 1, next);
        self.cursor = Position {
            line: line + 1,
            column: columns,
        };
        self.modified = true;
    }

    pub fn insert_char(&mut self, character: char) {
        if character == '\r' {
            return;
        }
        self.record();
        self.insert_raw(character);
    }

    /// Inserts a whole string, honouring embedded newlines (paste path).
    pub fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.record();
        for character in text.chars() {
            self.insert_raw(character);
        }
    }

    /// Splits the line at the caret, copying the current indentation.
    pub fn newline(&mut self) {
        self.record();
        self.newline_raw();
    }

    /// Removes the character before the caret, joining lines at column zero.
    pub fn backspace(&mut self) -> bool {
        let (line, column) = (self.cursor.line, self.cursor.column);
        if column == 0 && line == 0 {
            return false;
        }
        self.record();
        if column > 0 {
            let offset = Self::byte_of(&self.lines[line], column - 1);
            self.lines[line].remove(offset);
            self.cursor.column -= 1;
        } else {
            let current = self.lines.remove(line);
            let previous = line - 1;
            self.cursor.column = self.line_len(previous);
            self.lines[previous].push_str(&current);
            self.cursor.line = previous;
        }
        self.modified = true;
        true
    }

    /// Removes the character after the caret, joining the next line at end.
    pub fn delete(&mut self) -> bool {
        let (line, column) = (self.cursor.line, self.cursor.column);
        if column >= self.line_len(line) && line + 1 >= self.lines.len() {
            return false;
        }
        self.record();
        if column < self.line_len(line) {
            let offset = Self::byte_of(&self.lines[line], column);
            self.lines[line].remove(offset);
        } else {
            let next = self.lines.remove(line + 1);
            let column = self.line_len(line);
            self.lines[line].push_str(&next);
            self.cursor.column = column;
        }
        self.modified = true;
        true
    }

    /// Inserts spaces up to the next tab stop.
    pub fn tab(&mut self) {
        let spaces = TAB_WIDTH - self.cursor.column % TAB_WIDTH;
        self.record();
        for _ in 0..spaces {
            self.insert_raw(' ');
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor.column > 0 {
            self.cursor.column -= 1;
        } else if self.cursor.line > 0 {
            self.cursor.line -= 1;
            self.cursor.column = self.line_len(self.cursor.line);
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor.column < self.line_len(self.cursor.line) {
            self.cursor.column += 1;
        } else if self.cursor.line + 1 < self.lines.len() {
            self.cursor.line += 1;
            self.cursor.column = 0;
        }
    }

    pub fn move_up(&mut self) {
        if self.cursor.line == 0 {
            return;
        }
        self.cursor.line -= 1;
        self.cursor.column = self.cursor.column.min(self.line_len(self.cursor.line));
    }

    pub fn move_down(&mut self) {
        if self.cursor.line + 1 >= self.lines.len() {
            return;
        }
        self.cursor.line += 1;
        self.cursor.column = self.cursor.column.min(self.line_len(self.cursor.line));
    }

    pub fn move_home(&mut self) {
        self.cursor.column = 0;
    }

    /// Places the caret at the start of `index`, clamped to the document.
    pub fn jump_to_line(&mut self, index: usize) {
        self.cursor.line = index.min(self.lines.len() - 1);
        self.cursor.column = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor.column = self.line_len(self.cursor.line);
    }

    pub fn page_up(&mut self, rows: usize) {
        self.cursor.line = self.cursor.line.saturating_sub(rows);
        self.cursor.column = self.cursor.column.min(self.line_len(self.cursor.line));
    }

    pub fn page_down(&mut self, rows: usize) {
        self.cursor.line = (self.cursor.line + rows).min(self.lines.len() - 1);
        self.cursor.column = self.cursor.column.min(self.line_len(self.cursor.line));
    }

    /// Scrolls the view so the caret stays inside `rows` visible lines.
    pub fn scroll_into_view(&mut self, rows: usize) {
        let rows = rows.max(1);
        if self.cursor.line < self.scroll {
            self.scroll = self.cursor.line;
        } else if self.cursor.line >= self.scroll + rows {
            self.scroll = self.cursor.line + 1 - rows;
        }
        let max_scroll = self.lines.len().saturating_sub(rows);
        self.scroll = self.scroll.min(max_scroll);
    }

    pub fn undo(&mut self) -> bool {
        let Some(snapshot) = self.undo.pop() else {
            return false;
        };
        if self.redo.len() == MAX_UNDO {
            self.redo.remove(0);
        }
        self.redo.push(Snapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
        });
        self.lines = snapshot.lines;
        self.cursor = snapshot.cursor;
        self.cursor.column = self.cursor.column.min(self.line_len(self.cursor.line));
        self.modified = true;
        self.undos += 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(snapshot) = self.redo.pop() else {
            return false;
        };
        if self.undo.len() == MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(Snapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
        });
        self.lines = snapshot.lines;
        self.cursor = snapshot.cursor;
        self.cursor.column = self.cursor.column.min(self.line_len(self.cursor.line));
        self.modified = true;
        self.redos += 1;
        true
    }

    /// True when every line can be shown by the shipped font table.
    pub fn covered_by(&self, has_glyph: impl Fn(char) -> bool) -> bool {
        self.lines
            .iter()
            .all(|line| line.chars().all(|character| has_glyph(character)))
    }
}

#[cfg(test)]
mod tests;
