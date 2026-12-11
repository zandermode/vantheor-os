//! A compiler for a small C subset, targeting [`vantheor_vasm`].
//!
//! The subset is deliberately small and stated instead of implied:
//!
//! * one translation unit, functions only (no global variables, no structs, no
//!   unions, no enums, no typedefs, no preprocessor);
//! * `int`, `char`, `void` and pointers to them; every value is one 64-bit word,
//!   pointers are plain addresses and `char*` indexing loads one zero-extended
//!   byte;
//! * statements `int x = expr;`, `expr;`, assignment to a variable, `if`/`else`,
//!   `while`, `return`, nested blocks;
//! * operators `= == != < <= > >= + - * / % && || !` with the usual precedence,
//!   calls, string literals and `[]` indexing;
//! * no `break`, `continue`, `for`, `switch`, no structs, no function pointers,
//!   no varargs and no floating point.
//!
//! Calls follow the System V register order (`rdi`, `rsi`, `rdx`, `rcx`, `r8`,
//! `r9`) with at most six arguments. `write(fd, pointer, length)` and
//! `exit(status)` are builtins that become `int 0x40`, matching the kernel's
//! native user ABI, so the demo needs no libc at all.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A compile failure with the source line that caused it.
#[derive(Clone, PartialEq, Eq)]
pub struct Error {
    pub line: usize,
    pub message: String,
}

impl Error {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl core::fmt::Debug for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "line {}: {}", self.line, self.message)
    }
}

/// The generated assembly plus the counts reported at build time.
pub struct Assembly {
    pub text: String,
    pub functions: usize,
    pub strings: usize,
}

#[derive(Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Number(i64),
    Text(String),
    Punct(&'static str),
}

impl Token {
    fn describe(&self) -> String {
        match self {
            Token::Word(word) => format!("`{word}`"),
            Token::Number(number) => format!("`{number}`"),
            Token::Text(_) => "a string literal".to_string(),
            Token::Punct(punct) => format!("`{punct}`"),
        }
    }
}

const PUNCTUATION: [&str; 22] = [
    "==", "!=", "<=", ">=", "&&", "||", "(", ")", "{", "}", "[", "]", ";", ",", "=", "<", ">", "+",
    "-", "*", "/", "%",
];

fn tokenize(source: &str) -> Result<Vec<(Token, usize)>, Error> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut line = 1usize;
    let mut at = 0usize;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'\n' {
            line += 1;
            at += 1;
            continue;
        }
        if byte.is_ascii_whitespace() {
            at += 1;
            continue;
        }
        if byte == b'/' && at + 1 < bytes.len() && bytes[at + 1] == b'/' {
            while at < bytes.len() && bytes[at] != b'\n' {
                at += 1;
            }
            continue;
        }
        if byte == b'"' {
            at += 1;
            let mut text = String::new();
            loop {
                if at >= bytes.len() {
                    return Err(Error::new(line, "string literal is not terminated"));
                }
                let inner = bytes[at];
                if inner == b'"' {
                    at += 1;
                    break;
                }
                if inner == b'\n' {
                    return Err(Error::new(line, "string literal spans a line"));
                }
                if inner == b'\\' {
                    at += 1;
                    let escape = *bytes.get(at).ok_or_else(|| Error::new(line, "escape at end"))?;
                    text.push(match escape {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'0' => '\0',
                        b'\\' => '\\',
                        b'"' => '"',
                        _ => return Err(Error::new(line, "unknown escape")),
                    });
                    at += 1;
                    continue;
                }
                text.push(inner as char);
                at += 1;
            }
            tokens.push((Token::Text(text), line));
            continue;
        }
        if byte.is_ascii_digit() {
            let start = at;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric()) {
                at += 1;
            }
            let text = &source[start..at];
            let value = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
                Some(hex) => i64::from_str_radix(hex, 16),
                None => text.parse::<i64>(),
            }
            .map_err(|_| Error::new(line, "malformed number"))?;
            tokens.push((Token::Number(value), line));
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = at;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            tokens.push((Token::Word(source[start..at].to_string()), line));
            continue;
        }
        let mut matched = None;
        for punct in PUNCTUATION {
            if source[at..].starts_with(punct) {
                matched = Some(punct);
                break;
            }
        }
        let punct = matched.ok_or_else(|| Error::new(line, "unknown character"))?;
        tokens.push((Token::Punct(punct), line));
        at += punct.len();
    }
    Ok(tokens)
}

/// System V argument registers, in order.
const ARGUMENT_REGISTERS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];

/// Binary operator precedence, loosest first.
const LEVELS: [&[&str]; 6] = [
    &["||"],
    &["&&"],
    &["==", "!="],
    &["<", "<=", ">", ">="],
    &["+", "-"],
    &["*", "/", "%"],
];

struct Parser {
    tokens: Vec<(Token, usize)>,
    at: usize,
    line: usize,
    code: String,
    rodata: String,
    strings: Vec<String>,
    variables: Vec<(String, usize)>,
    slots: usize,
    labels: usize,
    functions: usize,
    epilogue: String,
}

impl Parser {
    fn current(&self) -> Option<&Token> {
        self.tokens.get(self.at).map(|(token, _)| token)
    }

    fn advance(&mut self) {
        if let Some((_, line)) = self.tokens.get(self.at) {
            self.line = *line;
        }
        self.at += 1;
    }

    fn error(&self, message: impl Into<String>) -> Error {
        Error::new(self.line, message)
    }

    fn peek_punct(&self, punct: &str) -> bool {
        matches!(self.current(), Some(Token::Punct(found)) if *found == punct)
    }

    fn take_punct(&mut self, punct: &str) -> bool {
        if self.peek_punct(punct) {
            self.advance();
            return true;
        }
        false
    }

    fn expect_punct(&mut self, punct: &str) -> Result<(), Error> {
        if self.take_punct(punct) {
            return Ok(());
        }
        Err(self.error(format!("expected `{punct}`")))
    }

    fn peek_word(&self, word: &str) -> bool {
        matches!(self.current(), Some(Token::Word(found)) if found == word)
    }

    fn take_word(&mut self, word: &str) -> bool {
        if self.peek_word(word) {
            self.advance();
            return true;
        }
        false
    }

    fn word(&mut self) -> Result<String, Error> {
        match self.current() {
            Some(Token::Word(word)) => {
                let word = word.clone();
                self.advance();
                Ok(word)
            }
            Some(other) => Err(self.error(format!("expected an identifier, found {}", other.describe()))),
            None => Err(self.error("expected an identifier, found end of file")),
        }
    }

    fn emit(&mut self, text: &str) {
        self.code.push_str(text);
    }

    fn label(&mut self, suffix: &str) -> String {
        self.labels += 1;
        format!("L{}{}", self.labels, suffix)
    }

    fn string_label(&mut self, text: &str) -> String {
        if let Some(index) = self.strings.iter().position(|known| known == text) {
            return format!("str${index}");
        }
        let index = self.strings.len();
        self.strings.push(text.to_string());
        let mut escaped = String::new();
        for character in text.chars() {
            match character {
                '\n' => escaped.push_str("\\n"),
                '\t' => escaped.push_str("\\t"),
                '\r' => escaped.push_str("\\r"),
                '\0' => escaped.push_str("\\0"),
                '\\' => escaped.push_str("\\\\"),
                '"' => escaped.push_str("\\\""),
                other => escaped.push(other),
            }
        }
        self.rodata.push_str(&format!("str${index}:\n    .string \"{escaped}\"\n"));
        format!("str${index}")
    }

    /// Consumes a type name and any `*` suffixes; every type is one word.
    fn type_name(&mut self) -> Result<(), Error> {
        if !(self.take_word("int") || self.take_word("char") || self.take_word("void")) {
            return Err(self.error("expected a type name"));
        }
        while self.take_punct("*") {}
        Ok(())
    }

    fn declare(&mut self, name: &str) -> usize {
        self.slots += 1;
        let slot = self.slots * 8;
        self.variables.push((name.to_string(), slot));
        slot
    }

    fn slot_of(&self, name: &str) -> Option<usize> {
        self.variables
            .iter()
            .rev()
            .find(|(known, _)| known == name)
            .map(|(_, slot)| *slot)
    }

    fn program(&mut self) -> Result<(), Error> {
        while self.current().is_some() {
            self.type_name()?;
            let name = self.word()?;
            self.expect_punct("(")?;
            let mut parameters: Vec<Option<String>> = Vec::new();
            let empty_parameters = self.peek_word("void")
                && matches!(self.tokens.get(self.at + 1), Some((Token::Punct(")"), _)));
            if empty_parameters {
                self.advance();
            } else if !self.peek_punct(")") {
                loop {
                    self.type_name()?;
                    let parameter = if matches!(self.current(), Some(Token::Word(_))) {
                        Some(self.word()?)
                    } else {
                        None
                    };
                    parameters.push(parameter);
                    if !self.take_punct(",") {
                        break;
                    }
                }
            }
            self.expect_punct(")")?;
            if self.take_punct(";") {
                continue; // a prototype; calls to it are resolved by the linker
            }
            self.expect_punct("{")?;
            self.function(&name, &parameters)?;
        }
        Ok(())
    }

    fn function(&mut self, name: &str, parameters: &[Option<String>]) -> Result<(), Error> {
        if parameters.iter().any(|parameter| parameter.is_none()) {
            return Err(self.error("a definition needs a name for every parameter"));
        }
        if parameters.len() > ARGUMENT_REGISTERS.len() {
            return Err(self.error("at most six parameters are supported"));
        }
        self.variables.clear();
        self.slots = 0;
        self.functions += 1;
        self.epilogue = format!("{name}$$return");

        let mut saved = String::new();
        for (index, parameter) in parameters.iter().enumerate() {
            let parameter_name = parameter.as_ref().expect("checked above");
            let slot = self.declare(parameter_name);
            saved.push_str(&format!(
                "    mov [rbp-{slot}], {}\n",
                ARGUMENT_REGISTERS[index]
            ));
        }

        let mut outer = String::new();
        core::mem::swap(&mut outer, &mut self.code);
        let mut result = Ok(());
        while !self.take_punct("}") {
            if self.current().is_none() {
                result = Err(self.error("unterminated function body"));
                break;
            }
            if let Err(error) = self.statement() {
                result = Err(error);
                break;
            }
        }
        let mut statements = String::new();
        core::mem::swap(&mut statements, &mut self.code);
        self.code = outer;
        result?;

        let frame = (self.slots * 8 + 15) & !15;
        self.code.push_str(&format!(".global {name}\n{name}:\n"));
        self.code.push_str("    push rbp\n    mov rbp, rsp\n");
        if frame > 0 {
            self.code.push_str(&format!("    sub rsp, {frame}\n"));
        }
        self.code.push_str(&saved);
        self.code.push_str(&statements);
        self.code.push_str(&format!("{}:\n", self.epilogue));
        self.code.push_str("    mov rsp, rbp\n    pop rbp\n    ret\n");
        Ok(())
    }

    fn statement(&mut self) -> Result<(), Error> {
        if self.take_punct(";") {
            return Ok(());
        }
        if self.take_punct("{") {
            while !self.take_punct("}") {
                if self.current().is_none() {
                    return Err(self.error("unterminated block"));
                }
                self.statement()?;
            }
            return Ok(());
        }
        if self.peek_word("int") || self.peek_word("char") {
            self.type_name()?;
            let name = self.word()?;
            let slot = self.declare(&name);
            if self.take_punct("=") {
                self.expression()?;
                self.emit(&format!("    mov [rbp-{slot}], rax\n"));
            } else {
                self.emit(&format!("    mov qword [rbp-{slot}], 0\n"));
            }
            self.expect_punct(";")?;
            return Ok(());
        }
        if self.take_word("if") {
            self.expect_punct("(")?;
            self.expression()?;
            self.expect_punct(")")?;
            let otherwise = self.label("$else");
            let end = self.label("$end");
            self.emit("    cmp rax, 0\n");
            self.emit(&format!("    je {otherwise}\n"));
            self.statement()?;
            self.emit(&format!("    jmp {end}\n{otherwise}:\n"));
            if self.take_word("else") {
                self.statement()?;
            }
            self.emit(&format!("{end}:\n"));
            return Ok(());
        }
        if self.take_word("while") {
            let top = self.label("$top");
            let end = self.label("$end");
            self.emit(&format!("{top}:\n"));
            self.expect_punct("(")?;
            self.expression()?;
            self.expect_punct(")")?;
            self.emit("    cmp rax, 0\n");
            self.emit(&format!("    je {end}\n"));
            self.statement()?;
            self.emit(&format!("    jmp {top}\n{end}:\n"));
            return Ok(());
        }
        if self.take_word("return") {
            if self.take_punct(";") {
                self.emit(&format!("    jmp {}\n", self.epilogue.clone()));
                return Ok(());
            }
            self.expression()?;
            self.expect_punct(";")?;
            self.emit(&format!("    jmp {}\n", self.epilogue.clone()));
            return Ok(());
        }
        if self.assignment()? {
            return Ok(());
        }
        self.expression()?;
        self.expect_punct(";")?;
        Ok(())
    }

    /// Consumes `name = expr;` and emits the store, or does nothing.
    fn assignment(&mut self) -> Result<bool, Error> {
        let Some(Token::Word(name)) = self.current().cloned() else {
            return Ok(false);
        };
        if !matches!(self.tokens.get(self.at + 1).map(|(token, _)| token), Some(Token::Punct("="))) {
            return Ok(false);
        }
        let slot = match self.slot_of(&name) {
            Some(slot) => slot,
            None => return Err(self.error(format!("unknown variable `{name}`"))),
        };
        self.advance();
        self.advance();
        self.expression()?;
        self.expect_punct(";")?;
        self.emit(&format!("    mov [rbp-{slot}], rax\n"));
        Ok(true)
    }

    fn expression(&mut self) -> Result<(), Error> {
        self.binary(0)
    }

    fn binary(&mut self, level: usize) -> Result<(), Error> {
        if level == LEVELS.len() {
            return self.unary();
        }
        self.binary(level + 1)?;
        loop {
            let operator = match self.current() {
                Some(Token::Punct(punct)) if LEVELS[level].iter().any(|known| known == punct) => *punct,
                _ => break,
            };
            self.advance();
            if operator == "&&" || operator == "||" {
                let truth = self.label(if operator == "&&" { "$false" } else { "$true" });
                let end = self.label("$end");
                self.emit("    cmp rax, 0\n");
                self.emit(&format!(
                    "    {} {truth}\n",
                    if operator == "&&" { "je" } else { "jne" }
                ));
                self.binary(level + 1)?;
                self.emit("    cmp rax, 0\n");
                self.emit(&format!(
                    "    {} {truth}\n",
                    if operator == "&&" { "je" } else { "jne" }
                ));
                self.emit(&format!(
                    "    mov rax, {}\n    jmp {end}\n{truth}:\n    mov rax, {}\n{end}:\n",
                    if operator == "&&" { 1 } else { 0 },
                    if operator == "&&" { 0 } else { 1 }
                ));
                continue;
            }
            self.emit("    push rax\n");
            self.binary(level + 1)?;
            self.emit("    pop rcx\n");
            match operator {
                "+" => self.emit("    add rax, rcx\n"),
                "-" => self.emit("    sub rcx, rax\n    mov rax, rcx\n"),
                "*" => self.emit("    imul rax, rcx\n"),
                "/" | "%" => {
                    self.emit(
                        "    mov rdx, rax\n    mov rax, rcx\n    mov rcx, rdx\n    cqo\n    idiv rcx\n",
                    );
                    if operator == "%" {
                        self.emit("    mov rax, rdx\n");
                    }
                }
                "==" | "!=" | "<" | "<=" | ">" | ">=" => {
                    let condition = match operator {
                        "==" => "sete",
                        "!=" => "setne",
                        "<" => "setl",
                        "<=" => "setle",
                        ">" => "setg",
                        _ => "setge",
                    };
                    self.emit("    cmp rcx, rax\n");
                    self.emit(&format!("    {condition} al\n    movzx rax, al\n"));
                }
                _ => return Err(self.error("unsupported operator")),
            }
        }
        Ok(())
    }

    fn unary(&mut self) -> Result<(), Error> {
        if self.take_punct("!") {
            self.unary()?;
            self.emit("    cmp rax, 0\n    sete al\n    movzx rax, al\n");
            return Ok(());
        }
        if self.take_punct("-") {
            self.unary()?;
            self.emit("    neg rax\n");
            return Ok(());
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<(), Error> {
        self.primary()?;
        while self.take_punct("[") {
            self.emit("    push rax\n");
            self.expression()?;
            self.expect_punct("]")?;
            self.emit("    mov rcx, rax\n    pop rax\n    movzx rax, byte [rax+rcx]\n");
        }
        Ok(())
    }

    fn primary(&mut self) -> Result<(), Error> {
        match self.current().cloned() {
            Some(Token::Number(value)) => {
                self.advance();
                self.emit(&format!("    mov rax, {value}\n"));
                Ok(())
            }
            Some(Token::Text(text)) => {
                self.advance();
                let label = self.string_label(&text);
                self.emit(&format!("    lea rax, {label}\n"));
                Ok(())
            }
            Some(Token::Word(name)) => {
                self.advance();
                if self.peek_punct("(") {
                    return self.call(&name);
                }
                let slot = self
                    .slot_of(&name)
                    .ok_or_else(|| self.error(format!("unknown variable `{name}`")))?;
                self.emit(&format!("    mov rax, [rbp-{slot}]\n"));
                Ok(())
            }
            Some(Token::Punct("(")) => {
                self.advance();
                self.expression()?;
                self.expect_punct(")")
            }
            Some(other) => Err(self.error(format!("expected an expression, found {}", other.describe()))),
            None => Err(self.error("expected an expression, found end of file")),
        }
    }

    fn call(&mut self, name: &str) -> Result<(), Error> {
        self.expect_punct("(")?;
        let mut arguments = 0usize;
        if !self.take_punct(")") {
            loop {
                self.expression()?;
                self.emit("    push rax\n");
                arguments += 1;
                if self.take_punct(",") {
                    continue;
                }
                self.expect_punct(")")?;
                break;
            }
        }
        match name {
            "write" => {
                if arguments != 3 {
                    return Err(self.error("write takes (fd, pointer, length)"));
                }
                self.emit("    pop rdx\n    pop rsi\n    pop rdi\n    mov rax, 1\n    int 0x40\n");
            }
            "exit" => {
                if arguments != 1 {
                    return Err(self.error("exit takes (status)"));
                }
                self.emit("    pop rdi\n    mov rax, 0\n    int 0x40\n");
            }
            _ => {
                if arguments > ARGUMENT_REGISTERS.len() {
                    return Err(self.error("at most six arguments are supported"));
                }
                for index in (0..arguments).rev() {
                    self.emit(&format!("    pop {}\n", ARGUMENT_REGISTERS[index]));
                }
                self.emit(&format!("    call {name}\n"));
            }
        }
        Ok(())
    }
}

/// Translates the C subset into the assembler's syntax.
pub fn translate(source: &str) -> Result<Assembly, Error> {
    let mut parser = Parser {
        tokens: tokenize(source)?,
        at: 0,
        line: 1,
        code: String::new(),
        rodata: String::new(),
        strings: Vec::new(),
        variables: Vec::new(),
        slots: 0,
        labels: 0,
        functions: 0,
        epilogue: String::new(),
    };
    parser.program()?;
    let mut text = String::from(".text\n");
    text.push_str(&parser.code);
    if !parser.rodata.is_empty() {
        text.push_str(".rodata\n");
        text.push_str(&parser.rodata);
    }
    Ok(Assembly {
        text,
        functions: parser.functions,
        strings: parser.strings.len(),
    })
}

/// Compiles the C subset straight to a linked ELF64 image.
pub fn compile(source: &str, entry: &str) -> Result<vantheor_vasm::Image, Error> {
    let assembly = translate(source)?;
    vantheor_vasm::compile(&assembly.text, entry)
        .map_err(|error| Error::new(error.line, format!("assembler rejected the output: {}", error.message)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asm(source: &str) -> String {
        translate(source).unwrap().text
    }

    #[test]
    fn a_function_gets_a_frame_and_returns() {
        let text = asm("int answer(void) { int value = 42; return value; }");
        assert!(text.contains(".global answer\nanswer:\n"));
        assert!(text.contains("    push rbp\n    mov rbp, rsp\n"));
        assert!(text.contains("    sub rsp, 16\n"));
        assert!(text.contains("    mov rax, 42\n"));
        assert!(text.contains("answer$$return:\n"));
        assert!(text.contains("    mov rsp, rbp\n    pop rbp\n    ret\n"));
    }

    #[test]
    fn parameters_are_stored_from_the_argument_registers() {
        let text = asm("int add(int left, int right) { return left + right; }");
        assert!(text.contains("    mov [rbp-8], rdi\n"));
        assert!(text.contains("    mov [rbp-16], rsi\n"));
        assert!(text.contains("    mov rax, [rbp-8]\n"));
        assert!(text.contains("    add rax, rcx\n"));
    }

    #[test]
    fn string_literals_land_in_rodata_once() {
        let assembly = translate(
            "int _start(void) { char *a = \"hi\"; char *b = \"hi\"; return a[0] + b[0]; }",
        )
        .unwrap();
        assert_eq!(assembly.strings, 1);
        assert_eq!(assembly.text.matches("str$0:").count(), 1);
        assert!(assembly.text.contains("    lea rax, str$0\n"));
        assert!(assembly.text.contains("    movzx rax, byte [rax+rcx]\n"));
        assert!(assembly.text.ends_with('\n'));
    }

    #[test]
    fn while_and_if_emit_branches() {
        let text = asm(
            "int f(int n) { int total = 0; while (n > 0) { if (n == 3) { total = total + 1; } else { total = total + 2; } n = n - 1; } return total; }",
        );
        assert!(text.contains("$top:\n"));
        assert!(text.contains("$else:\n"));
        assert!(text.contains("    je "));
        assert!(text.contains("    jmp "));
    }

    #[test]
    fn short_circuit_operators_use_their_own_labels() {
        let text = asm("int f(int a, int b) { return a && b; }");
        assert!(text.contains("$false:\n"));
        let text = asm("int f(int a, int b) { return a || b; }");
        assert!(text.contains("$true:\n"));
    }

    #[test]
    fn division_and_remainder_use_idiv() {
        let text = asm("int f(int a, int b) { return a / b + a % b; }");
        assert!(text.contains("    cqo\n    idiv rcx\n"));
        assert!(text.contains("    mov rax, rdx\n"));
    }

    #[test]
    fn builtins_become_the_native_syscall() {
        let text = asm(
            "int write(int fd, char *text, int length);\nvoid exit(int status);\n\
             int _start(void) { write(1, \"x\", 1); exit(0); }",
        );
        assert!(text.contains("    pop rdx\n    pop rsi\n    pop rdi\n    mov rax, 1\n    int 0x40\n"));
        assert!(text.contains("    pop rdi\n    mov rax, 0\n    int 0x40\n"));
    }

    #[test]
    fn user_calls_pop_their_arguments_in_reverse() {
        let text = asm(
            "int plus(int a, int b) { return a + b; }\nint _start(void) { return plus(1, 2); }",
        );
        assert!(text.contains("    mov [rbp-8], rdi\n    mov [rbp-16], rsi\n"));
        assert!(text.contains("    pop rsi\n    pop rdi\n    call plus\n"));
    }

    #[test]
    fn unknown_variables_and_bad_syntax_are_reported_with_a_line() {
        let error = translate("int f(void) { return missing; }").err().unwrap();
        assert_eq!(error.line, 1);
        assert!(error.message.contains("unknown variable"));
        let error = translate("int f(void) { return 1 }").err().unwrap();
        assert!(error.message.contains("expected `;`"));
    }

    #[test]
    fn prototypes_are_accepted_without_parameter_names() {
        let text = asm("int write(int, char *, int);\nint _start(void) { return 0; }");
        assert!(!text.contains("write:\n"));
    }

    #[test]
    fn a_compiled_program_links_to_an_image() {
        let image = compile(
            "int write(int fd, char *text, int length);\nvoid exit(int status);\n\
             int length_of(char *text) { int index = 0; while (text[index] != 0) { index = index + 1; } return index; }\n\
             int _start(void) { char *message = \"hi\"; write(1, message, length_of(message)); exit(0); }",
            "_start",
        )
        .unwrap();
        assert!(image.entry >= vantheor_vasm::TEXT_BASE);
        assert!(image.entry < image.text + image.text_len as u64);
        assert_eq!(&image.bytes[..4], b"\x7fELF");
        assert!(image.text_len > 0);
        assert!(image.rodata_len >= 3);
    }

    #[test]
    fn too_many_parameters_are_refused() {
        let error = translate("int f(int a, int b, int c, int d, int e, int g, int h) { return 0; }")
            .err()
            .unwrap();
        assert!(error.message.contains("six parameters"));
    }
}
