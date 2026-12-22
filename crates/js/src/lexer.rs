//! Tokenizer for the JavaScript subset.
//!
//! The lexer owns no lookahead: the parser keeps one current token and can
//! snapshot both the token and the lexer position to try an alternative, which
//! is what arrow-function heads and template continuations need.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Eof,
    Ident(String),
    Number(f64),
    Str(String),
    /// `` `text${ `` — the cursor sits after the `${`.
    TemplateHead(String),
    /// `` }text${ `` — produced by [`Lexer::continue_template`].
    TemplateMiddle(String),
    /// `` }text` `` — produced by [`Lexer::continue_template`].
    TemplateTail(String),

    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Dot,
    Spread,
    Semi,
    Comma,
    Question,
    QuestionDot,
    Colon,
    Arrow,
    Assign,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    PlusPlus,
    MinusMinus,
    Lt,
    Gt,
    Le,
    Ge,
    EqEq,
    NotEq,
    StrictEq,
    StrictNeq,
    AndAnd,
    OrOr,
    Nullish,
    Bang,
    Tilde,
    Amp,
    Pipe,
    Caret,
    Shl,
    Shr,
    UShr,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PercentAssign,
    StarStarAssign,
    ShlAssign,
    ShrAssign,
    UShrAssign,
    AmpAssign,
    PipeAssign,
    CaretAssign,
    AndAssign,
    OrAssign,
    NullishAssign,

    KwBreak,
    KwCase,
    KwCatch,
    KwClass,
    KwConst,
    KwContinue,
    KwDefault,
    KwDelete,
    KwDo,
    KwElse,
    KwExport,
    KwExtends,
    KwFalse,
    KwFinally,
    KwFor,
    KwFunction,
    KwIf,
    KwImport,
    KwIn,
    KwInstanceof,
    KwLet,
    KwNew,
    KwNull,
    KwReturn,
    KwSuper,
    KwSwitch,
    KwThis,
    KwThrow,
    KwTrue,
    KwTry,
    KwTypeof,
    KwVar,
    KwVoid,
    KwWhile,
    KwWith,
    KwYield,
}

#[derive(Clone)]
pub struct Lexer<'a> {
    source: &'a str,
    pos: usize,
    pub line: u32,
}

impl<'a> Lexer<'a> {
    pub fn new(source: &'a str) -> Self {
        let mut lexer = Lexer {
            source,
            pos: 0,
            line: 1,
        };
        // A leading BOM is not part of the program.
        if lexer.source.starts_with('\u{feff}') {
            lexer.pos = '\u{feff}'.len_utf8();
        }
        // A shebang line is skipped, the way a script host ignores it.
        if lexer.source[lexer.pos..].starts_with("#!") {
            while let Some(c) = lexer.peek() {
                if c == '\n' {
                    break;
                }
                lexer.bump();
            }
        }
        lexer
    }

    fn peek(&self) -> Option<char> {
        self.source[self.pos..].chars().next()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.source[self.pos..].chars().nth(offset)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn skip_space(&mut self) -> Result<(), String> {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('/') if self.peek_at(1) == Some('/') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some('/') if self.peek_at(1) == Some('*') => {
                    self.bump();
                    self.bump();
                    let mut closed = false;
                    while let Some(c) = self.bump() {
                        if c == '*' && self.peek() == Some('/') {
                            self.bump();
                            closed = true;
                            break;
                        }
                    }
                    if !closed {
                        return Err("未闭合的块注释".to_string());
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    pub fn next_token(&mut self) -> Result<Token, String> {
        self.skip_space()?;
        let c = match self.peek() {
            Some(c) => c,
            None => return Ok(Token::Eof),
        };
        if c == '`' {
            self.bump();
            return self.read_template(true);
        }
        if c == '"' || c == '\'' {
            self.bump();
            return Ok(Token::Str(self.read_string(c)?));
        }
        if c.is_ascii_digit() || (c == '.' && self.peek_at(1).is_some_and(|d| d.is_ascii_digit())) {
            return self.read_number();
        }
        if is_ident_start(c) {
            return Ok(self.read_ident());
        }
        self.bump();
        let token = match c {
            '(' => Token::LParen,
            ')' => Token::RParen,
            '{' => Token::LBrace,
            '}' => Token::RBrace,
            '[' => Token::LBracket,
            ']' => Token::RBracket,
            ';' => Token::Semi,
            ',' => Token::Comma,
            ':' => Token::Colon,
            '~' => Token::Tilde,
            '.' => {
                if self.eat('.') {
                    if self.eat('.') {
                        Token::Spread
                    } else {
                        return Err("意外的 '..'".to_string());
                    }
                } else {
                    Token::Dot
                }
            }
            '?' => {
                if self.eat('.') {
                    // `?.` followed by a digit is a conditional, not optional chaining.
                    if self.peek().is_some_and(|d| d.is_ascii_digit()) {
                        Token::Question
                    } else {
                        Token::QuestionDot
                    }
                } else if self.eat('?') {
                    if self.eat('=') {
                        Token::NullishAssign
                    } else {
                        Token::Nullish
                    }
                } else {
                    Token::Question
                }
            }
            '=' => {
                if self.eat('=') {
                    if self.eat('=') {
                        Token::StrictEq
                    } else {
                        Token::EqEq
                    }
                } else if self.eat('>') {
                    Token::Arrow
                } else {
                    Token::Assign
                }
            }
            '!' => {
                if self.eat('=') {
                    if self.eat('=') {
                        Token::StrictNeq
                    } else {
                        Token::NotEq
                    }
                } else {
                    Token::Bang
                }
            }
            '+' => {
                if self.eat('+') {
                    Token::PlusPlus
                } else if self.eat('=') {
                    Token::PlusAssign
                } else {
                    Token::Plus
                }
            }
            '-' => {
                if self.eat('-') {
                    Token::MinusMinus
                } else if self.eat('=') {
                    Token::MinusAssign
                } else {
                    Token::Minus
                }
            }
            '*' => {
                if self.eat('*') {
                    if self.eat('=') {
                        Token::StarStarAssign
                    } else {
                        Token::StarStar
                    }
                } else if self.eat('=') {
                    Token::StarAssign
                } else {
                    Token::Star
                }
            }
            '/' => {
                if self.eat('=') {
                    Token::SlashAssign
                } else {
                    Token::Slash
                }
            }
            '%' => {
                if self.eat('=') {
                    Token::PercentAssign
                } else {
                    Token::Percent
                }
            }
            '<' => {
                if self.eat('<') {
                    if self.eat('=') {
                        Token::ShlAssign
                    } else {
                        Token::Shl
                    }
                } else if self.eat('=') {
                    Token::Le
                } else {
                    Token::Lt
                }
            }
            '>' => {
                if self.eat('>') {
                    if self.eat('>') {
                        if self.eat('=') {
                            Token::UShrAssign
                        } else {
                            Token::UShr
                        }
                    } else if self.eat('=') {
                        Token::ShrAssign
                    } else {
                        Token::Shr
                    }
                } else if self.eat('=') {
                    Token::Ge
                } else {
                    Token::Gt
                }
            }
            '&' => {
                if self.eat('&') {
                    if self.eat('=') {
                        Token::AndAssign
                    } else {
                        Token::AndAnd
                    }
                } else if self.eat('=') {
                    Token::AmpAssign
                } else {
                    Token::Amp
                }
            }
            '|' => {
                if self.eat('|') {
                    if self.eat('=') {
                        Token::OrAssign
                    } else {
                        Token::OrOr
                    }
                } else if self.eat('=') {
                    Token::PipeAssign
                } else {
                    Token::Pipe
                }
            }
            '^' => {
                if self.eat('=') {
                    Token::CaretAssign
                } else {
                    Token::Caret
                }
            }
            other => return Err(format!("意外的字符 '{other}'")),
        };
        Ok(token)
    }

    fn read_ident(&mut self) -> Token {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                self.bump();
            } else {
                break;
            }
        }
        let text = &self.source[start..self.pos];
        match text {
            "break" => Token::KwBreak,
            "case" => Token::KwCase,
            "catch" => Token::KwCatch,
            "class" => Token::KwClass,
            "const" => Token::KwConst,
            "continue" => Token::KwContinue,
            "default" => Token::KwDefault,
            "delete" => Token::KwDelete,
            "do" => Token::KwDo,
            "else" => Token::KwElse,
            "export" => Token::KwExport,
            "extends" => Token::KwExtends,
            "false" => Token::KwFalse,
            "finally" => Token::KwFinally,
            "for" => Token::KwFor,
            "function" => Token::KwFunction,
            "if" => Token::KwIf,
            "import" => Token::KwImport,
            "in" => Token::KwIn,
            "instanceof" => Token::KwInstanceof,
            "let" => Token::KwLet,
            "new" => Token::KwNew,
            "null" => Token::KwNull,
            "return" => Token::KwReturn,
            "super" => Token::KwSuper,
            "switch" => Token::KwSwitch,
            "this" => Token::KwThis,
            "throw" => Token::KwThrow,
            "true" => Token::KwTrue,
            "try" => Token::KwTry,
            "typeof" => Token::KwTypeof,
            "var" => Token::KwVar,
            "void" => Token::KwVoid,
            "while" => Token::KwWhile,
            "with" => Token::KwWith,
            "yield" => Token::KwYield,
            _ => Token::Ident(text.to_string()),
        }
    }

    fn read_number(&mut self) -> Result<Token, String> {
        let start = self.pos;
        if self.peek() == Some('0') {
            match self.peek_at(1) {
                Some('x') | Some('X') => {
                    self.bump();
                    self.bump();
                    let digits_start = self.pos;
                    while let Some(c) = self.peek() {
                        if c.is_ascii_hexdigit() || c == '_' {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    let text: String = self.source[digits_start..self.pos]
                        .chars()
                        .filter(|c| *c != '_')
                        .collect();
                    if text.is_empty() {
                        return Err("十六进制数字缺少数位".to_string());
                    }
                    let value = u64::from_str_radix(&text, 16)
                        .map(|v| v as f64)
                        .unwrap_or(f64::NAN);
                    return Ok(Token::Number(value));
                }
                Some('b') | Some('B') => {
                    self.bump();
                    self.bump();
                    let digits_start = self.pos;
                    while let Some(c) = self.peek() {
                        if c == '0' || c == '1' || c == '_' {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    let text: String = self.source[digits_start..self.pos]
                        .chars()
                        .filter(|c| *c != '_')
                        .collect();
                    if text.is_empty() {
                        return Err("二进制数字缺少数位".to_string());
                    }
                    let value = u64::from_str_radix(&text, 2)
                        .map(|v| v as f64)
                        .unwrap_or(f64::NAN);
                    return Ok(Token::Number(value));
                }
                Some('o') | Some('O') => {
                    self.bump();
                    self.bump();
                    let digits_start = self.pos;
                    while let Some(c) = self.peek() {
                        if ('0'..='7').contains(&c) || c == '_' {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    let text: String = self.source[digits_start..self.pos]
                        .chars()
                        .filter(|c| *c != '_')
                        .collect();
                    if text.is_empty() {
                        return Err("八进制数字缺少数位".to_string());
                    }
                    let value = u64::from_str_radix(&text, 8)
                        .map(|v| v as f64)
                        .unwrap_or(f64::NAN);
                    return Ok(Token::Number(value));
                }
                _ => {}
            }
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '_' {
                self.bump();
            } else {
                break;
            }
        }
        if self.peek() == Some('.') && self.peek_at(1) != Some('.') {
            self.bump();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            let save = self.pos;
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            let digits_start = self.pos;
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.pos == digits_start {
                // Not an exponent after all.
                self.pos = save;
            }
        }
        // BigInt suffix: parsed as a plain number, the engine has no BigInt.
        if self.peek() == Some('n') {
            self.bump();
        }
        let text: String = self.source[start..self.pos]
            .chars()
            .filter(|c| *c != '_')
            .collect();
        let text = text.trim_end_matches('n');
        let value: f64 = text
            .parse()
            .map_err(|_| format!("无效的数字字面量 '{text}'"))?;
        Ok(Token::Number(value))
    }

    fn read_string(&mut self, quote: char) -> Result<String, String> {
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err("未闭合的字符串".to_string()),
                Some(c) if c == quote => return Ok(out),
                Some('\n') => return Err("字符串中不能直接换行".to_string()),
                Some('\\') => self.read_escape(&mut out)?,
                Some(c) => out.push(c),
            }
        }
    }

    fn read_escape(&mut self, out: &mut String) -> Result<(), String> {
        let c = match self.bump() {
            Some(c) => c,
            None => return Err("未完成的转义序列".to_string()),
        };
        match c {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000c}'),
            'v' => out.push('\u{000b}'),
            '0' => {
                // `\0` is NUL unless followed by another digit (legacy octal).
                if self.peek().is_some_and(|d| d.is_ascii_digit()) {
                    let mut value = 0u32;
                    let mut count = 1;
                    while count < 3 {
                        match self.peek() {
                            Some(d @ '0'..='7') => {
                                value = value * 8 + d.to_digit(8).unwrap_or(0);
                                self.bump();
                                count += 1;
                            }
                            _ => break,
                        }
                    }
                    if let Some(ch) = char::from_u32(value) {
                        out.push(ch);
                    }
                } else {
                    out.push('\0');
                }
            }
            'x' => {
                let value = self.read_hex(2)?;
                out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
            'u' => {
                if self.eat('{') {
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
                    if !self.eat('}') || digits == 0 {
                        return Err("无效的 \\u{...} 转义".to_string());
                    }
                    out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
                } else {
                    let value = self.read_hex(4)?;
                    // Combine a UTF-16 surrogate pair when the next escape is one.
                    if (0xd800..0xdc00).contains(&value)
                        && self.peek() == Some('\\')
                        && self.peek_at(1) == Some('u')
                    {
                        let save = self.pos;
                        self.bump();
                        self.bump();
                        if let Ok(low) = self.read_hex(4) {
                            if (0xdc00..0xe000).contains(&low) {
                                let combined = 0x10000 + ((value - 0xd800) << 10) + (low - 0xdc00);
                                out.push(char::from_u32(combined).unwrap_or('\u{fffd}'));
                                return Ok(());
                            }
                        }
                        self.pos = save;
                    }
                    out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
                }
            }
            '\n' => {} // line continuation
            '\r' => {
                if self.peek() == Some('\n') {
                    self.bump();
                }
            }
            other => out.push(other),
        }
        Ok(())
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

    /// Reads template text after a backtick (`start == true`) or after a `}`
    /// that closed an interpolation (`start == false`).
    fn read_template(&mut self, start: bool) -> Result<Token, String> {
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err("未闭合的模板字符串".to_string()),
                Some('`') => {
                    return Ok(if start {
                        Token::Str(out)
                    } else {
                        Token::TemplateTail(out)
                    });
                }
                Some('$') if self.peek() == Some('{') => {
                    self.bump();
                    return Ok(if start {
                        Token::TemplateHead(out)
                    } else {
                        Token::TemplateMiddle(out)
                    });
                }
                Some('\\') => self.read_escape(&mut out)?,
                Some('\r') => {
                    // Template literals normalise CRLF to LF.
                    if self.peek() == Some('\n') {
                        self.bump();
                    }
                    out.push('\n');
                }
                Some(c) => out.push(c),
            }
        }
    }

    /// Continues a template literal after the `}` that closed an expression.
    pub fn continue_template(&mut self) -> Result<Token, String> {
        self.read_template(false)
    }

    /// Re-reads a regular expression literal. The parser calls this when `/`
    /// or `/=` appears where a primary expression is expected; the cursor is
    /// already past the opening slash.
    pub fn read_regex(&mut self, starts_with_equals: bool) -> Result<(String, String), String> {
        let mut pattern = String::new();
        if starts_with_equals {
            pattern.push('=');
        }
        let mut in_class = false;
        loop {
            let c = self.bump().ok_or_else(|| "未闭合的正则表达式".to_string())?;
            if c == '\n' {
                return Err("正则表达式中不能直接换行".to_string());
            }
            if c == '\\' {
                pattern.push(c);
                match self.bump() {
                    Some(next) if next != '\n' => pattern.push(next),
                    _ => return Err("未完成的正则转义".to_string()),
                }
                continue;
            }
            if c == '[' {
                in_class = true;
            } else if c == ']' {
                in_class = false;
            } else if c == '/' && !in_class {
                break;
            }
            pattern.push(c);
        }
        let mut flags = String::new();
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                flags.push(c);
                self.bump();
            } else {
                break;
            }
        }
        Ok((pattern, flags))
    }
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphabetic() || (c as u32) >= 0x80
}

fn is_ident_continue(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit() || c == '\u{200c}' || c == '\u{200d}'
}

/// Collects the keywords that cannot be plain identifiers; exported for the
/// parser's reserved-word checks.
pub fn is_reserved(name: &str) -> bool {
    matches!(
        name,
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
    )
}

/// Convenience for callers that want to lex a whole file into tokens.
pub fn tokenize(source: &str) -> Result<Vec<Token>, String> {
    let mut lexer = Lexer::new(source);
    let mut out = Vec::new();
    loop {
        let token = lexer.next_token()?;
        let done = token == Token::Eof;
        out.push(token);
        if done {
            return Ok(out);
        }
    }
}
