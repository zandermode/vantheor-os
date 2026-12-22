//! Small backtracking regular-expression engine.
//!
//! Supported syntax: literals, `.`, character classes with ranges and
//! negation, the `\d \D \w \W \s \S \b \B` escapes, anchors `^` and `$`,
//! capturing and non-capturing groups, alternation, and the quantifiers
//! `* + ? {n} {n,} {n,m}` with an optional lazy `?`. Flags: `i`, `m`, `s`,
//! `g`, `y`, `u`. Lookaround and backreferences are not implemented.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone)]
pub struct Regex {
    pub source: String,
    pub flags: String,
    ignore_case: bool,
    multiline: bool,
    dot_all: bool,
    pub global: bool,
    pub sticky: bool,
    program: Vec<Inst>,
    group_count: usize,
}

#[derive(Clone)]
enum Inst {
    Char(char),
    Any,
    Class { negated: bool, items: Vec<ClassItem> },
    Start,
    End,
    WordBoundary(bool),
    Split(usize, usize),
    Jump(usize),
    Save(usize),
    Match,
}

#[derive(Clone)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

#[derive(Clone, Debug)]
pub struct Match {
    /// Byte offsets into the searched string.
    pub start: usize,
    pub end: usize,
    pub groups: Vec<Option<(usize, usize)>>,
}

enum Node {
    Empty,
    Char(char),
    Any,
    Class { negated: bool, items: Vec<ClassItem> },
    Start,
    End,
    WordBoundary(bool),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Group { index: Option<usize>, node: Box<Node> },
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
}

impl Regex {
    pub fn compile(pattern: &str, flags: &str) -> Result<Regex, String> {
        let mut ignore_case = false;
        let mut multiline = false;
        let mut dot_all = false;
        let mut global = false;
        let mut sticky = false;
        for flag in flags.chars() {
            match flag {
                'i' => ignore_case = true,
                'm' => multiline = true,
                's' => dot_all = true,
                'g' => global = true,
                'y' => sticky = true,
                'u' | 'd' | 'v' => {}
                other => return Err(format!("无效的正则标志 '{other}'")),
            }
        }
        let mut parser = Parser {
            chars: pattern.chars().collect(),
            pos: 0,
            groups: 0,
        };
        let node = parser.parse_alt()?;
        if parser.pos < parser.chars.len() {
            return Err("正则表达式中有未闭合的括号".to_string());
        }
        let group_count = parser.groups;
        let mut program = Vec::new();
        program.push(Inst::Save(0));
        emit(&node, &mut program);
        program.push(Inst::Save(1));
        program.push(Inst::Match);
        Ok(Regex {
            source: pattern.to_string(),
            flags: flags.to_string(),
            ignore_case,
            multiline,
            dot_all,
            global,
            sticky,
            program,
            group_count,
        })
    }

    /// Finds the first match at or after byte offset `from`.
    pub fn find(&self, text: &str, from: usize) -> Option<Match> {
        let chars: Vec<char> = text.chars().collect();
        let mut byte_at = Vec::with_capacity(chars.len() + 1);
        let mut offset = 0;
        for c in &chars {
            byte_at.push(offset);
            offset += c.len_utf8();
        }
        byte_at.push(offset);
        let start_char = chars
            .iter()
            .enumerate()
            .take_while(|(index, _)| byte_at[*index] < from)
            .count();
        for at in start_char..=chars.len() {
            if self.sticky && at > start_char {
                break;
            }
            let mut slots = vec![None; (self.group_count + 1) * 2];
            let mut steps = 0u32;
            let mut depth = 0u32;
            if let Some(_end) = self.run(0, at, &chars, &mut slots, &mut steps, &mut depth) {
                let mut groups = Vec::with_capacity(self.group_count + 1);
                for index in 0..=self.group_count {
                    groups.push(match (slots[index * 2], slots[index * 2 + 1]) {
                        (Some(a), Some(b)) => Some((byte_at[a], byte_at[b])),
                        _ => None,
                    });
                }
                let start = slots[0].unwrap_or(at);
                let end = slots[1].unwrap_or(at);
                return Some(Match {
                    start: byte_at[start],
                    end: byte_at[end],
                    groups,
                });
            }
        }
        None
    }

    fn char_eq(&self, a: char, b: char) -> bool {
        if self.ignore_case {
            a.eq_ignore_ascii_case(&b)
                || a.to_lowercase().eq(b.to_lowercase())
        } else {
            a == b
        }
    }

    fn class_match(&self, c: char, negated: bool, items: &[ClassItem]) -> bool {
        let mut hit = false;
        for item in items {
            let matched = match item {
                ClassItem::Single(target) => self.char_eq(c, *target),
                ClassItem::Range(low, high) => {
                    if self.ignore_case {
                        let lower = c.to_ascii_lowercase();
                        let low = low.to_ascii_lowercase();
                        let high = high.to_ascii_lowercase();
                        lower >= low && lower <= high
                    } else {
                        c >= *low && c <= *high
                    }
                }
                ClassItem::Digit => c.is_ascii_digit(),
                ClassItem::NotDigit => !c.is_ascii_digit(),
                ClassItem::Word => is_word(c),
                ClassItem::NotWord => !is_word(c),
                ClassItem::Space => c.is_whitespace(),
                ClassItem::NotSpace => !c.is_whitespace(),
            };
            if matched {
                hit = true;
                break;
            }
        }
        if negated { !hit } else { hit }
    }

    fn run(
        &self,
        pc: usize,
        pos: usize,
        chars: &[char],
        slots: &mut Vec<Option<usize>>,
        steps: &mut u32,
        depth: &mut u32,
    ) -> Option<usize> {
        let mut pc = pc;
        let mut pos = pos;
        loop {
            *steps += 1;
            if *steps > 400_000 || *depth > 2500 {
                return None;
            }
            match &self.program[pc] {
                Inst::Char(c) => {
                    if pos < chars.len() && self.char_eq(chars[pos], *c) {
                        pos += 1;
                        pc += 1;
                    } else {
                        return None;
                    }
                }
                Inst::Any => {
                    if pos < chars.len() && (self.dot_all || chars[pos] != '\n') {
                        pos += 1;
                        pc += 1;
                    } else {
                        return None;
                    }
                }
                Inst::Class { negated, items } => {
                    if pos < chars.len() && self.class_match(chars[pos], *negated, items) {
                        pos += 1;
                        pc += 1;
                    } else {
                        return None;
                    }
                }
                Inst::Start => {
                    if pos == 0 || (self.multiline && chars[pos - 1] == '\n') {
                        pc += 1;
                    } else {
                        return None;
                    }
                }
                Inst::End => {
                    if pos == chars.len() || (self.multiline && chars[pos] == '\n') {
                        pc += 1;
                    } else {
                        return None;
                    }
                }
                Inst::WordBoundary(negated) => {
                    let left = pos > 0 && is_word(chars[pos - 1]);
                    let right = pos < chars.len() && is_word(chars[pos]);
                    let boundary = left != right;
                    if boundary != *negated {
                        pc += 1;
                    } else {
                        return None;
                    }
                }
                Inst::Save(slot) => {
                    let old = slots[*slot];
                    slots[*slot] = Some(pos);
                    let result = {
                        *depth += 1;
                        let result = self.run(pc + 1, pos, chars, slots, steps, depth);
                        *depth -= 1;
                        result
                    };
                    if result.is_none() {
                        slots[*slot] = old;
                    }
                    return result;
                }
                Inst::Jump(target) => {
                    pc = *target;
                }
                Inst::Split(first, second) => {
                    let saved = slots.clone();
                    let result = {
                        *depth += 1;
                        let result = self.run(*first, pos, chars, slots, steps, depth);
                        *depth -= 1;
                        result
                    };
                    if result.is_some() {
                        return result;
                    }
                    *slots = saved;
                    pc = *second;
                }
                Inst::Match => return Some(pos),
            }
        }
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    groups: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.bump();
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            items.push(self.parse_term()?);
        }
        match items.len() {
            0 => Ok(Node::Empty),
            1 => Ok(items.pop().unwrap()),
            _ => Ok(Node::Seq(items)),
        }
    }

    fn parse_term(&mut self) -> Result<Node, String> {
        let atom = self.parse_atom()?;
        let Some(c) = self.peek() else {
            return Ok(atom);
        };
        let (min, max) = match c {
            '*' => {
                self.bump();
                (0, None)
            }
            '+' => {
                self.bump();
                (1, None)
            }
            '?' => {
                self.bump();
                (0, Some(1))
            }
            '{' => match self.try_braces()? {
                Some(bounds) => bounds,
                None => return Ok(atom),
            },
            _ => return Ok(atom),
        };
        let greedy = if self.peek() == Some('?') {
            self.bump();
            false
        } else {
            true
        };
        Ok(Node::Repeat {
            node: alloc::boxed::Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn try_braces(&mut self) -> Result<Option<(u32, Option<u32>)>, String> {
        let save = self.pos;
        self.bump(); // {
        let mut min_text = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                min_text.push(c);
                self.bump();
            } else {
                break;
            }
        }
        if min_text.is_empty() {
            self.pos = save;
            return Ok(None);
        }
        let min: u32 = min_text.parse().unwrap_or(0);
        let max = if self.peek() == Some(',') {
            self.bump();
            let mut max_text = String::new();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    max_text.push(c);
                    self.bump();
                } else {
                    break;
                }
            }
            if max_text.is_empty() {
                None
            } else {
                Some(max_text.parse().unwrap_or(min))
            }
        } else {
            Some(min)
        };
        if self.peek() != Some('}') {
            self.pos = save;
            return Ok(None);
        }
        self.bump();
        Ok(Some((min, max)))
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let c = self.bump().ok_or_else(|| "正则表达式意外结束".to_string())?;
        match c {
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Start),
            '$' => Ok(Node::End),
            '(' => {
                let mut index = None;
                if self.peek() == Some('?') {
                    self.bump();
                    match self.peek() {
                        Some(':') => {
                            self.bump();
                        }
                        Some('=') | Some('!') => {
                            return Err("不支持正则前瞻断言".to_string());
                        }
                        Some('<') => {
                            return Err("不支持正则命名分组".to_string());
                        }
                        _ => return Err("无效的正则分组".to_string()),
                    }
                } else {
                    self.groups += 1;
                    index = Some(self.groups);
                }
                let node = self.parse_alt()?;
                if self.bump() != Some(')') {
                    return Err("正则分组缺少 ')'".to_string());
                }
                Ok(Node::Group {
                    index,
                    node: alloc::boxed::Box::new(node),
                })
            }
            '[' => self.parse_class(),
            '\\' => self.parse_escape(),
            ')' => Err("正则表达式中有多余的 ')'".to_string()),
            '*' | '+' | '?' => Err("正则量词缺少目标".to_string()),
            other => Ok(Node::Char(other)),
        }
    }

    fn parse_escape(&mut self) -> Result<Node, String> {
        let c = self.bump().ok_or_else(|| "正则转义意外结束".to_string())?;
        let node = match c {
            'd' => Node::Class {
                negated: false,
                items: vec![ClassItem::Digit],
            },
            'D' => Node::Class {
                negated: false,
                items: vec![ClassItem::NotDigit],
            },
            'w' => Node::Class {
                negated: false,
                items: vec![ClassItem::Word],
            },
            'W' => Node::Class {
                negated: false,
                items: vec![ClassItem::NotWord],
            },
            's' => Node::Class {
                negated: false,
                items: vec![ClassItem::Space],
            },
            'S' => Node::Class {
                negated: false,
                items: vec![ClassItem::NotSpace],
            },
            'b' => Node::WordBoundary(false),
            'B' => Node::WordBoundary(true),
            'n' => Node::Char('\n'),
            't' => Node::Char('\t'),
            'r' => Node::Char('\r'),
            'f' => Node::Char('\u{000c}'),
            'v' => Node::Char('\u{000b}'),
            '0' => Node::Char('\0'),
            'x' => {
                let value = self.read_hex(2)?;
                Node::Char(char::from_u32(value).unwrap_or('\u{fffd}'))
            }
            'u' => {
                if self.peek() == Some('{') {
                    self.bump();
                    let mut value = 0u32;
                    let mut digits = 0;
                    while let Some(d) = self.peek() {
                        if let Some(v) = d.to_digit(16) {
                            value = value.saturating_mul(16).saturating_add(v);
                            self.bump();
                            digits += 1;
                        } else {
                            break;
                        }
                    }
                    if self.bump() != Some('}') || digits == 0 {
                        return Err("无效的正则 \\u 转义".to_string());
                    }
                    Node::Char(char::from_u32(value).unwrap_or('\u{fffd}'))
                } else {
                    let value = self.read_hex(4)?;
                    Node::Char(char::from_u32(value).unwrap_or('\u{fffd}'))
                }
            }
            other => Node::Char(other),
        };
        Ok(node)
    }

    fn read_hex(&mut self, count: usize) -> Result<u32, String> {
        let mut value = 0u32;
        for _ in 0..count {
            let c = self.peek().ok_or_else(|| "未完成的十六进制转义".to_string())?;
            let digit = c.to_digit(16).ok_or_else(|| "无效的十六进制转义".to_string())?;
            self.bump();
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        let negated = if self.peek() == Some('^') {
            self.bump();
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let Some(c) = self.peek() else {
                return Err("正则字符类缺少 ']'".to_string());
            };
            if c == ']' && !first {
                self.bump();
                break;
            }
            first = false;
            let item = self.parse_class_item()?;
            // A range `a-z` only applies to single characters.
            if let ClassItem::Single(start) = &item {
                if self.peek() == Some('-')
                    && self.chars.get(self.pos + 1).is_some_and(|next| *next != ']')
                {
                    self.bump();
                    let end_item = self.parse_class_item()?;
                    if let ClassItem::Single(end) = end_item {
                        items.push(ClassItem::Range(*start, end));
                        continue;
                    }
                    items.push(item);
                    items.push(ClassItem::Single('-'));
                    items.push(end_item);
                    continue;
                }
            }
            items.push(item);
        }
        Ok(Node::Class { negated, items })
    }

    fn parse_class_item(&mut self) -> Result<ClassItem, String> {
        let c = self.bump().ok_or_else(|| "正则字符类意外结束".to_string())?;
        if c != '\\' {
            return Ok(ClassItem::Single(c));
        }
        let escape = self.bump().ok_or_else(|| "正则转义意外结束".to_string())?;
        Ok(match escape {
            'd' => ClassItem::Digit,
            'D' => ClassItem::NotDigit,
            'w' => ClassItem::Word,
            'W' => ClassItem::NotWord,
            's' => ClassItem::Space,
            'S' => ClassItem::NotSpace,
            'n' => ClassItem::Single('\n'),
            't' => ClassItem::Single('\t'),
            'r' => ClassItem::Single('\r'),
            'b' => ClassItem::Single('\u{0008}'),
            'f' => ClassItem::Single('\u{000c}'),
            'v' => ClassItem::Single('\u{000b}'),
            '0' => ClassItem::Single('\0'),
            other => ClassItem::Single(other),
        })
    }
}

fn emit(node: &Node, program: &mut Vec<Inst>) {
    match node {
        Node::Empty => {}
        Node::Char(c) => program.push(Inst::Char(*c)),
        Node::Any => program.push(Inst::Any),
        Node::Class { negated, items } => program.push(Inst::Class {
            negated: *negated,
            items: items.clone(),
        }),
        Node::Start => program.push(Inst::Start),
        Node::End => program.push(Inst::End),
        Node::WordBoundary(negated) => program.push(Inst::WordBoundary(*negated)),
        Node::Seq(items) => {
            for item in items {
                emit(item, program);
            }
        }
        Node::Alt(branches) => {
            let mut jumps = Vec::new();
            for (index, branch) in branches.iter().enumerate() {
                if index + 1 < branches.len() {
                    let split = program.len();
                    program.push(Inst::Split(split + 1, 0));
                    emit(branch, program);
                    jumps.push(program.len());
                    program.push(Inst::Jump(0));
                    let next = program.len();
                    program[split] = Inst::Split(split + 1, next);
                } else {
                    emit(branch, program);
                }
            }
            let end = program.len();
            for jump in jumps {
                program[jump] = Inst::Jump(end);
            }
        }
        Node::Group { index, node } => {
            if let Some(index) = index {
                program.push(Inst::Save(index * 2));
                emit(node, program);
                program.push(Inst::Save(index * 2 + 1));
            } else {
                emit(node, program);
            }
        }
        Node::Repeat {
            node,
            min,
            max,
            greedy,
        } => {
            for _ in 0..*min {
                emit(node, program);
            }
            match max {
                None => {
                    let start = program.len();
                    let split = program.len();
                    program.push(Inst::Split(0, 0));
                    emit(node, program);
                    program.push(Inst::Jump(start));
                    let after = program.len();
                    program[split] = if *greedy {
                        Inst::Split(split + 1, after)
                    } else {
                        Inst::Split(after, split + 1)
                    };
                }
                Some(maximum) => {
                    for _ in *min..*maximum {
                        let split = program.len();
                        program.push(Inst::Split(0, 0));
                        emit(node, program);
                        let after = program.len();
                        program[split] = if *greedy {
                            Inst::Split(split + 1, after)
                        } else {
                            Inst::Split(after, split + 1)
                        };
                    }
                }
            }
        }
    }
}
