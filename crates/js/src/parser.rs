//! Recursive-descent parser with a Pratt expression core.
//!
//! Statements are parsed directly; expressions use binding powers so the
//! precedence table is one readable match. Speculative parsing (arrow heads,
//! `for` heads, getter/setter prefixes) snapshots the token and the lexer,
//! because the lexer keeps no lookahead of its own.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::*;
use crate::lexer::{Lexer, Token};

#[derive(Clone)]
struct State<'a> {
    lexer: Lexer<'a>,
    cur: Token,
    cur_line: u32,
    last_line: u32,
}

pub struct Parser<'a> {
    state: State<'a>,
    no_in: bool,
}

pub fn parse_program(source: &str) -> Result<Program, String> {
    let mut parser = Parser::new(source)?;
    let body = parser.parse_statements(None)?;
    if parser.state.cur != Token::Eof {
        return Err(format!("第 {} 行：多余的 token {:?}", parser.state.cur_line, parser.state.cur));
    }
    Ok(Program { body })
}

impl<'a> Parser<'a> {
    pub fn new(source: &'a str) -> Result<Self, String> {
        let mut lexer = Lexer::new(source);
        let cur = lexer.next_token()?;
        let line = lexer.line;
        Ok(Parser {
            state: State {
                lexer,
                cur,
                cur_line: line,
                last_line: 1,
            },
            no_in: false,
        })
    }

    fn advance(&mut self) -> Result<(), String> {
        self.state.last_line = self.state.cur_line;
        let token = self.state.lexer.next_token()?;
        self.state.cur_line = self.state.lexer.line;
        self.state.cur = token;
        Ok(())
    }

    fn err<T>(&self, message: &str) -> Result<T, String> {
        Err(format!("第 {} 行：{}", self.state.cur_line, message))
    }

    fn check(&self, token: &Token) -> bool {
        self.state.cur == *token
    }

    fn eat(&mut self, token: &Token) -> Result<bool, String> {
        if self.check(token) {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect(&mut self, token: &Token, what: &str) -> Result<(), String> {
        if self.check(token) {
            self.advance()?;
            Ok(())
        } else {
            self.err(&format!("期望 {what}，实际是 {:?}", self.state.cur))
        }
    }

    fn is_ident(&self, name: &str) -> bool {
        matches!(&self.state.cur, Token::Ident(text) if text == name)
    }

    /// True when the token after the current one satisfies `test`, without
    /// consuming anything.
    fn lookahead(&self, test: impl FnOnce(&Token) -> bool) -> Result<bool, String> {
        let mut lexer = self.state.lexer.clone();
        let next = lexer.next_token()?;
        Ok(test(&next))
    }

    fn snapshot(&self) -> State<'a> {
        self.state.clone()
    }

    fn restore(&mut self, state: State<'a>) {
        self.state = state;
    }

    /// Automatic semicolon insertion: a line break, `}`, or end of input ends
    /// a statement that did not write its own semicolon.
    fn semicolon(&mut self) -> Result<(), String> {
        if self.eat(&Token::Semi)? {
            return Ok(());
        }
        if matches!(self.state.cur, Token::RBrace | Token::Eof) || self.state.cur == Token::Eof {
            return Ok(());
        }
        if self.state.cur_line > self.state.last_line {
            return Ok(());
        }
        self.err("缺少分号")
    }

    fn parse_statements(&mut self, close: Option<Token>) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        loop {
            if let Some(token) = &close {
                if self.check(token) {
                    self.advance()?;
                    return Ok(out);
                }
            }
            if self.check(&Token::Eof) {
                if close.is_some() {
                    return self.err("代码块没有闭合");
                }
                return Ok(out);
            }
            out.push(self.parse_statement()?);
        }
    }

    fn parse_statement(&mut self) -> Result<Stmt, String> {
        match &self.state.cur {
            Token::LBrace => {
                self.advance()?;
                Ok(Stmt::Block(self.parse_statements(Some(Token::RBrace))?))
            }
            Token::Semi => {
                self.advance()?;
                Ok(Stmt::Empty)
            }
            Token::KwVar | Token::KwLet | Token::KwConst => {
                let kind = match self.state.cur {
                    Token::KwVar => VarKind::Var,
                    Token::KwLet => VarKind::Let,
                    _ => VarKind::Const,
                };
                self.advance()?;
                let decls = self.parse_var_declarators(kind, true)?;
                self.semicolon()?;
                Ok(Stmt::VarDecl { kind, decls })
            }
            Token::KwFunction => {
                let decl = self.parse_function_decl(false)?;
                Ok(Stmt::FunctionDecl(decl))
            }
            Token::KwClass => {
                let decl = self.parse_class_decl()?;
                Ok(Stmt::ClassDecl(decl))
            }
            Token::KwIf => self.parse_if(),
            Token::KwWhile => self.parse_while(),
            Token::KwDo => self.parse_do_while(),
            Token::KwFor => self.parse_for(),
            Token::KwSwitch => self.parse_switch(),
            Token::KwReturn => {
                self.advance()?;
                let value = if matches!(
                    self.state.cur,
                    Token::Semi | Token::RBrace | Token::Eof
                ) || self.state.cur_line > self.state.last_line
                {
                    None
                } else {
                    Some(self.parse_expression()?)
                };
                self.semicolon()?;
                Ok(Stmt::Return(value))
            }
            Token::KwBreak => {
                self.advance()?;
                let label = self.parse_optional_label()?;
                self.semicolon()?;
                Ok(Stmt::Break(label))
            }
            Token::KwContinue => {
                self.advance()?;
                let label = self.parse_optional_label()?;
                self.semicolon()?;
                Ok(Stmt::Continue(label))
            }
            Token::KwThrow => {
                self.advance()?;
                let value = self.parse_expression()?;
                self.semicolon()?;
                Ok(Stmt::Throw(value))
            }
            Token::KwTry => self.parse_try(),
            Token::KwWith => self.err("不支持 with 语句"),
            Token::KwExport | Token::KwImport => {
                self.err("不支持 ES 模块 import/export")
            }
            Token::Ident(name) if name == "async" => {
                if self.lookahead(|t| matches!(t, Token::KwFunction))? {
                    self.advance()?;
                    let decl = self.parse_function_decl(true)?;
                    Ok(Stmt::FunctionDecl(decl))
                } else {
                    self.parse_expr_statement()
                }
            }
            Token::Ident(_) if self.lookahead(|t| matches!(t, Token::Colon))? => {
                let label = match core::mem::replace(&mut self.state.cur, Token::Eof) {
                    Token::Ident(text) => text,
                    _ => unreachable!(),
                };
                self.advance()?; // lexes the ':'
                self.expect(&Token::Colon, "':'")?;
                let body = self.parse_statement()?;
                Ok(Stmt::Labeled {
                    label,
                    body: Box::new(body),
                })
            }
            _ => self.parse_expr_statement(),
        }
    }

    fn parse_expr_statement(&mut self) -> Result<Stmt, String> {
        let expr = self.parse_expression()?;
        self.semicolon()?;
        Ok(Stmt::Expr(expr))
    }

    fn parse_optional_label(&mut self) -> Result<Option<String>, String> {
        if let Token::Ident(name) = &self.state.cur {
            // A label must stay on the same line as break/continue.
            if self.state.cur_line <= self.state.last_line {
                let name = name.clone();
                self.advance()?;
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    fn parse_if(&mut self) -> Result<Stmt, String> {
        self.advance()?;
        self.expect(&Token::LParen, "'('")?;
        let test = self.parse_expression()?;
        self.expect(&Token::RParen, "')'")?;
        let consequent = Box::new(self.parse_statement()?);
        let alternate = if self.eat(&Token::KwElse)? {
            Some(Box::new(self.parse_statement()?))
        } else {
            None
        };
        Ok(Stmt::If {
            test,
            consequent,
            alternate,
        })
    }

    fn parse_while(&mut self) -> Result<Stmt, String> {
        self.advance()?;
        self.expect(&Token::LParen, "'('")?;
        let test = self.parse_expression()?;
        self.expect(&Token::RParen, "')'")?;
        let body = Box::new(self.parse_statement()?);
        Ok(Stmt::While { test, body })
    }

    fn parse_do_while(&mut self) -> Result<Stmt, String> {
        self.advance()?;
        let body = Box::new(self.parse_statement()?);
        self.expect(&Token::KwWhile, "'while'")?;
        self.expect(&Token::LParen, "'('")?;
        let test = self.parse_expression()?;
        self.expect(&Token::RParen, "')'")?;
        let _ = self.eat(&Token::Semi)?;
        Ok(Stmt::DoWhile { body, test })
    }

    fn parse_for(&mut self) -> Result<Stmt, String> {
        self.advance()?;
        self.expect(&Token::LParen, "'('")?;
        // `for (let x of ...)` / `for (const k in ...)` / `for (x of ...)`.
        if matches!(self.state.cur, Token::KwVar | Token::KwLet | Token::KwConst) {
            let kind = match self.state.cur {
                Token::KwVar => VarKind::Var,
                Token::KwLet => VarKind::Let,
                _ => VarKind::Const,
            };
            self.advance()?;
            let saved_no_in = self.no_in;
            self.no_in = true;
            let pattern = self.parse_pattern()?;
            let first_default = if self.eat(&Token::Assign)? {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            if self.check(&Token::KwIn) || self.is_ident("of") {
                let is_of = self.is_ident("of");
                self.advance()?;
                self.no_in = saved_no_in;
                let right = if is_of {
                    self.parse_assignment()?
                } else {
                    self.parse_expression()?
                };
                self.expect(&Token::RParen, "')'")?;
                let body = Box::new(self.parse_statement()?);
                let left = ForLeft::VarDecl { kind, pattern };
                return Ok(if is_of {
                    Stmt::ForOf { left, right, body }
                } else {
                    Stmt::ForIn { left, right, body }
                });
            }
            self.no_in = saved_no_in;
            let mut decls = Vec::new();
            let init_value = if let Some(default) = first_default {
                Some(default)
            } else if self.eat(&Token::Assign)? {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            decls.push(VarDeclarator {
                pattern,
                init: init_value,
            });
            while self.eat(&Token::Comma)? {
                let pattern = self.parse_pattern()?;
                let init = if self.eat(&Token::Assign)? {
                    Some(self.parse_assignment()?)
                } else {
                    None
                };
                decls.push(VarDeclarator { pattern, init });
            }
            self.expect(&Token::Semi, "';'")?;
            let test = if self.check(&Token::Semi) {
                None
            } else {
                Some(self.parse_expression()?)
            };
            self.expect(&Token::Semi, "';'")?;
            let update = if self.check(&Token::RParen) {
                None
            } else {
                Some(self.parse_expression()?)
            };
            self.expect(&Token::RParen, "')'")?;
            let body = Box::new(self.parse_statement()?);
            return Ok(Stmt::For {
                init: Some(ForInit::VarDecl { kind, decls }),
                test,
                update,
                body,
            });
        }
        if !self.check(&Token::Semi) {
            let saved_no_in = self.no_in;
            self.no_in = true;
            let expr = self.parse_expression()?;
            self.no_in = saved_no_in;
            if self.check(&Token::KwIn) || self.is_ident("of") {
                let is_of = self.is_ident("of");
                self.advance()?;
                let right = if is_of {
                    self.parse_assignment()?
                } else {
                    self.parse_expression()?
                };
                self.expect(&Token::RParen, "')'")?;
                let body = Box::new(self.parse_statement()?);
                let left = ForLeft::Pattern(self.expr_to_pattern(expr)?);
                return Ok(if is_of {
                    Stmt::ForOf { left, right, body }
                } else {
                    Stmt::ForIn { left, right, body }
                });
            }
            self.expect(&Token::Semi, "';'")?;
            let test = if self.check(&Token::Semi) {
                None
            } else {
                Some(self.parse_expression()?)
            };
            self.expect(&Token::Semi, "';'")?;
            let update = if self.check(&Token::RParen) {
                None
            } else {
                Some(self.parse_expression()?)
            };
            self.expect(&Token::RParen, "')'")?;
            let body = Box::new(self.parse_statement()?);
            return Ok(Stmt::For {
                init: Some(ForInit::Expr(expr)),
                test,
                update,
                body,
            });
        }
        // for (;;)
        self.expect(&Token::Semi, "';'")?;
        let test = if self.check(&Token::Semi) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect(&Token::Semi, "';'")?;
        let update = if self.check(&Token::RParen) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect(&Token::RParen, "')'")?;
        let body = Box::new(self.parse_statement()?);
        Ok(Stmt::For {
            init: None,
            test,
            update,
            body,
        })
    }

    fn parse_switch(&mut self) -> Result<Stmt, String> {
        self.advance()?;
        self.expect(&Token::LParen, "'('")?;
        let discriminant = self.parse_expression()?;
        self.expect(&Token::RParen, "')'")?;
        self.expect(&Token::LBrace, "'{'")?;
        let mut cases = Vec::new();
        while !self.check(&Token::RBrace) {
            if self.check(&Token::Eof) {
                return self.err("switch 没有闭合");
            }
            let test = if self.eat(&Token::KwCase)? {
                let test = self.parse_expression()?;
                self.expect(&Token::Colon, "':'")?;
                Some(test)
            } else if self.eat(&Token::KwDefault)? {
                self.expect(&Token::Colon, "':'")?;
                None
            } else {
                return self.err("switch 中只能出现 case 或 default");
            };
            let mut body = Vec::new();
            while !matches!(
                self.state.cur,
                Token::KwCase | Token::KwDefault | Token::RBrace | Token::Eof
            ) {
                body.push(self.parse_statement()?);
            }
            cases.push(SwitchCase { test, body });
        }
        self.expect(&Token::RBrace, "'}'")?;
        Ok(Stmt::Switch { discriminant, cases })
    }

    fn parse_try(&mut self) -> Result<Stmt, String> {
        self.advance()?;
        self.expect(&Token::LBrace, "'{'")?;
        let block = self.parse_statements(Some(Token::RBrace))?;
        let catch = if self.eat(&Token::KwCatch)? {
            let param = if self.eat(&Token::LParen)? {
                let pattern = self.parse_pattern()?;
                self.expect(&Token::RParen, "')'")?;
                Some(pattern)
            } else {
                None
            };
            self.expect(&Token::LBrace, "'{'")?;
            let body = self.parse_statements(Some(Token::RBrace))?;
            Some(CatchClause { param, body })
        } else {
            None
        };
        let finally = if self.eat(&Token::KwFinally)? {
            self.expect(&Token::LBrace, "'{'")?;
            Some(self.parse_statements(Some(Token::RBrace))?)
        } else {
            None
        };
        if catch.is_none() && finally.is_none() {
            return self.err("try 需要 catch 或 finally");
        }
        Ok(Stmt::Try {
            block,
            catch,
            finally,
        })
    }

    fn parse_var_declarators(
        &mut self,
        kind: VarKind,
        require_init: bool,
    ) -> Result<Vec<VarDeclarator>, String> {
        let mut decls = Vec::new();
        loop {
            let pattern = self.parse_pattern()?;
            let init = if self.eat(&Token::Assign)? {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            if require_init && init.is_none() && matches!(kind, VarKind::Const) {
                return self.err("const 声明必须带初始值");
            }
            decls.push(VarDeclarator { pattern, init });
            if !self.eat(&Token::Comma)? {
                return Ok(decls);
            }
        }
    }

    fn parse_function_decl(&mut self, is_async: bool) -> Result<FunctionDecl, String> {
        self.expect(&Token::KwFunction, "'function'")?;
        let is_generator = self.eat(&Token::Star)?;
        let name = self.parse_binding_name()?;
        let params = self.parse_params()?;
        self.expect(&Token::LBrace, "'{'")?;
        let body = self.parse_statements(Some(Token::RBrace))?;
        Ok(FunctionDecl {
            name,
            params,
            body,
            is_async,
            is_generator,
        })
    }

    fn parse_class_decl(&mut self) -> Result<ClassDecl, String> {
        self.expect(&Token::KwClass, "'class'")?;
        let name = self.parse_binding_name()?;
        let super_class = if self.eat(&Token::KwExtends)? {
            Some(self.parse_lhs()?)
        } else {
            None
        };
        let methods = self.parse_class_body()?;
        Ok(ClassDecl {
            name,
            super_class,
            methods,
        })
    }

    fn parse_class_body(&mut self) -> Result<Vec<MethodDef>, String> {
        self.expect(&Token::LBrace, "'{'")?;
        let mut methods = Vec::new();
        while !self.check(&Token::RBrace) {
            if self.check(&Token::Eof) {
                return self.err("class 没有闭合");
            }
            if self.eat(&Token::Semi)? {
                continue;
            }
            methods.push(self.parse_method_def(true)?);
        }
        self.expect(&Token::RBrace, "'}'")?;
        Ok(methods)
    }

    fn parse_method_def(&mut self, in_class: bool) -> Result<MethodDef, String> {
        let mut is_static = false;
        let mut is_async = false;
        let mut is_generator = false;
        let mut kind = MethodKind::Method;
        if in_class && self.is_ident("static") && !self.lookahead(|t| matches!(t, Token::LParen))? {
            // `static` as a method name is allowed; treat it as a modifier only
            // when something else follows.
            let state = self.snapshot();
            self.advance()?;
            if self.check(&Token::LParen) {
                self.restore(state);
            } else {
                is_static = true;
            }
        }
        if self.is_ident("async") && !self.lookahead(|t| matches!(t, Token::LParen | Token::Colon))? {
            self.advance()?;
            is_async = true;
        }
        if self.eat(&Token::Star)? {
            is_generator = true;
        }
        if (self.is_ident("get") || self.is_ident("set"))
            && !self.lookahead(|t| matches!(t, Token::LParen | Token::Colon | Token::Comma | Token::RBrace))?
        {
            let is_get = self.is_ident("get");
            self.advance()?;
            kind = if is_get { MethodKind::Get } else { MethodKind::Set };
        }
        let key = self.parse_property_key()?;
        if self.check(&Token::LParen) {
            if in_class
                && !is_static
                && kind == MethodKind::Method
                && matches!(&key, PropKey::Name(name) if name == "constructor")
            {
                kind = MethodKind::Constructor;
            }
            let params = self.parse_params()?;
            self.expect(&Token::LBrace, "'{'")?;
            let body = self.parse_statements(Some(Token::RBrace))?;
            Ok(MethodDef {
                key,
                kind,
                is_static,
                params,
                body,
                is_async,
                is_generator,
            })
        } else if !in_class && self.eat(&Token::Colon)? {
            // Object literal `key: value` is handled by the caller; this path
            // is not used.
            self.err("内部解析错误：方法定义缺少参数列表")
        } else {
            self.err("方法定义缺少参数列表")
        }
    }

    fn parse_property_key(&mut self) -> Result<PropKey, String> {
        if self.eat(&Token::LBracket)? {
            let expr = self.parse_assignment()?;
            self.expect(&Token::RBracket, "']'")?;
            return Ok(PropKey::Computed(expr));
        }
        match core::mem::replace(&mut self.state.cur, Token::Eof) {
            Token::Ident(name) => {
                self.advance()?;
                Ok(PropKey::Name(name))
            }
            Token::Str(text) => {
                self.advance()?;
                Ok(PropKey::Name(text))
            }
            Token::Number(value) => {
                self.advance()?;
                Ok(PropKey::Name(crate::numfmt::number_to_string(value)))
            }
            Token::KwDefault => {
                self.advance()?;
                Ok(PropKey::Name("default".to_string()))
            }
            Token::KwIn => {
                self.advance()?;
                Ok(PropKey::Name("in".to_string()))
            }
            Token::KwClass => {
                self.advance()?;
                Ok(PropKey::Name("class".to_string()))
            }
            Token::KwNew => {
                self.advance()?;
                Ok(PropKey::Name("new".to_string()))
            }
            Token::KwDelete => {
                self.advance()?;
                Ok(PropKey::Name("delete".to_string()))
            }
            Token::KwTypeof => {
                self.advance()?;
                Ok(PropKey::Name("typeof".to_string()))
            }
            Token::KwReturn => {
                self.advance()?;
                Ok(PropKey::Name("return".to_string()))
            }
            Token::KwThis => {
                self.advance()?;
                Ok(PropKey::Name("this".to_string()))
            }
            Token::KwFunction => {
                self.advance()?;
                Ok(PropKey::Name("function".to_string()))
            }
            Token::KwVar => {
                self.advance()?;
                Ok(PropKey::Name("var".to_string()))
            }
            Token::KwConst => {
                self.advance()?;
                Ok(PropKey::Name("const".to_string()))
            }
            Token::KwLet => {
                self.advance()?;
                Ok(PropKey::Name("let".to_string()))
            }
            Token::KwIf => {
                self.advance()?;
                Ok(PropKey::Name("if".to_string()))
            }
            Token::KwElse => {
                self.advance()?;
                Ok(PropKey::Name("else".to_string()))
            }
            Token::KwFor => {
                self.advance()?;
                Ok(PropKey::Name("for".to_string()))
            }
            Token::KwWhile => {
                self.advance()?;
                Ok(PropKey::Name("while".to_string()))
            }
            Token::KwDo => {
                self.advance()?;
                Ok(PropKey::Name("do".to_string()))
            }
            Token::KwTry => {
                self.advance()?;
                Ok(PropKey::Name("try".to_string()))
            }
            Token::KwCatch => {
                self.advance()?;
                Ok(PropKey::Name("catch".to_string()))
            }
            Token::KwFinally => {
                self.advance()?;
                Ok(PropKey::Name("finally".to_string()))
            }
            Token::KwThrow => {
                self.advance()?;
                Ok(PropKey::Name("throw".to_string()))
            }
            Token::KwSwitch => {
                self.advance()?;
                Ok(PropKey::Name("switch".to_string()))
            }
            Token::KwCase => {
                self.advance()?;
                Ok(PropKey::Name("case".to_string()))
            }
            Token::KwBreak => {
                self.advance()?;
                Ok(PropKey::Name("break".to_string()))
            }
            Token::KwContinue => {
                self.advance()?;
                Ok(PropKey::Name("continue".to_string()))
            }
            Token::KwNull => {
                self.advance()?;
                Ok(PropKey::Name("null".to_string()))
            }
            Token::KwTrue => {
                self.advance()?;
                Ok(PropKey::Name("true".to_string()))
            }
            Token::KwFalse => {
                self.advance()?;
                Ok(PropKey::Name("false".to_string()))
            }
            Token::KwExtends => {
                self.advance()?;
                Ok(PropKey::Name("extends".to_string()))
            }
            Token::KwSuper => {
                self.advance()?;
                Ok(PropKey::Name("super".to_string()))
            }
            Token::KwInstanceof => {
                self.advance()?;
                Ok(PropKey::Name("instanceof".to_string()))
            }
            Token::KwVoid => {
                self.advance()?;
                Ok(PropKey::Name("void".to_string()))
            }
            Token::KwYield => {
                self.advance()?;
                Ok(PropKey::Name("yield".to_string()))
            }
            other => {
                self.state.cur = other;
                self.err("期望属性名")
            }
        }
    }

    fn parse_binding_name(&mut self) -> Result<String, String> {
        match core::mem::replace(&mut self.state.cur, Token::Eof) {
            Token::Ident(name) => {
                self.advance()?;
                Ok(name)
            }
            other => {
                self.state.cur = other;
                self.err("期望标识符")
            }
        }
    }

    fn parse_params(&mut self) -> Result<Vec<Param>, String> {
        self.expect(&Token::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.check(&Token::RParen) {
            if self.check(&Token::Eof) {
                return self.err("参数列表没有闭合");
            }
            let rest = self.eat(&Token::Spread)?;
            let pattern = self.parse_pattern()?;
            let default = if !rest && self.eat(&Token::Assign)? {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            params.push(Param {
                pattern,
                default,
                rest,
            });
            if !self.eat(&Token::Comma)? {
                break;
            }
            if rest {
                return self.err("剩余参数之后不能再有参数");
            }
        }
        self.expect(&Token::RParen, "')'")?;
        Ok(params)
    }

    fn parse_pattern(&mut self) -> Result<Pattern, String> {
        if self.check(&Token::LBracket) {
            self.advance()?;
            let mut elems = Vec::new();
            while !self.check(&Token::RBracket) {
                if self.check(&Token::Eof) {
                    return self.err("数组模式没有闭合");
                }
                if self.eat(&Token::Comma)? {
                    elems.push(ArrayPatternElem {
                        target: None,
                        default: None,
                        rest: false,
                    });
                    continue;
                }
                let rest = self.eat(&Token::Spread)?;
                let target = self.parse_pattern()?;
                let default = if !rest && self.eat(&Token::Assign)? {
                    Some(self.parse_assignment()?)
                } else {
                    None
                };
                elems.push(ArrayPatternElem {
                    target: Some(target),
                    default,
                    rest,
                });
                if !self.eat(&Token::Comma)? {
                    break;
                }
                if rest {
                    break;
                }
            }
            self.expect(&Token::RBracket, "']'")?;
            return Ok(Pattern::Array(elems));
        }
        if self.check(&Token::LBrace) {
            self.advance()?;
            let mut props = Vec::new();
            while !self.check(&Token::RBrace) {
                if self.check(&Token::Eof) {
                    return self.err("对象模式没有闭合");
                }
                if self.eat(&Token::Spread)? {
                    let value = self.parse_pattern()?;
                    props.push(ObjectPatternProp {
                        key: String::new(),
                        computed: false,
                        value,
                        default: None,
                        rest: true,
                    });
                    if !self.eat(&Token::Comma)? {
                        break;
                    }
                    continue;
                }
                let computed = self.check(&Token::LBracket);
                let key = match self.parse_property_key()? {
                    PropKey::Name(name) => name,
                    PropKey::Computed(expr) => {
                        // Computed keys in patterns are only supported when they
                        // are simple string/number literals.
                        match expr {
                            Expr::Str(text) => text,
                            Expr::Number(value) => crate::numfmt::number_to_string(value),
                            _ => return self.err("解构模式不支持非常量计算键"),
                        }
                    }
                };
                let value = if self.eat(&Token::Colon)? {
                    self.parse_pattern()?
                } else if computed {
                    return self.err("计算键解构需要指定目标");
                } else {
                    Pattern::Name(key.clone())
                };
                let default = if self.eat(&Token::Assign)? {
                    Some(self.parse_assignment()?)
                } else {
                    None
                };
                props.push(ObjectPatternProp {
                    key,
                    computed,
                    value,
                    default,
                    rest: false,
                });
                if !self.eat(&Token::Comma)? {
                    break;
                }
            }
            self.expect(&Token::RBrace, "'}'")?;
            return Ok(Pattern::Object(props));
        }
        let name = self.parse_binding_name()?;
        Ok(Pattern::Name(name))
    }

    fn expr_to_pattern(&self, expr: Expr) -> Result<Pattern, String> {
        match expr {
            Expr::Ident(name) => Ok(Pattern::Name(name)),
            Expr::Array(elems) => {
                let mut out = Vec::new();
                for elem in elems {
                    match elem {
                        ArrayElem::Hole => out.push(ArrayPatternElem {
                            target: None,
                            default: None,
                            rest: false,
                        }),
                        ArrayElem::Spread(inner) => out.push(ArrayPatternElem {
                            target: Some(self.expr_to_pattern(inner)?),
                            default: None,
                            rest: true,
                        }),
                        ArrayElem::Expr(inner) => {
                            let (target, default) = match inner {
                                Expr::Assign {
                                    op: AssignOp::Assign,
                                    target,
                                    value,
                                } => (*target, Some(*value)),
                                other => (other, None),
                            };
                            out.push(ArrayPatternElem {
                                target: Some(self.expr_to_pattern(target)?),
                                default,
                                rest: false,
                            });
                        }
                    }
                }
                Ok(Pattern::Array(out))
            }
            Expr::Object(props) => {
                let mut out = Vec::new();
                for prop in props {
                    match prop {
                        ObjectProp::Spread(inner) => out.push(ObjectPatternProp {
                            key: String::new(),
                            computed: false,
                            value: self.expr_to_pattern(inner)?,
                            default: None,
                            rest: true,
                        }),
                        ObjectProp::Init { key, value } => {
                            let key_name = match key {
                                PropKey::Name(name) => name,
                                PropKey::Computed(Expr::Str(text)) => text,
                                PropKey::Computed(Expr::Number(n)) => {
                                    crate::numfmt::number_to_string(n)
                                }
                                PropKey::Computed(_) => {
                                    return Err("解构模式不支持非常量计算键".to_string());
                                }
                            };
                            let (target, default) = match value {
                                Expr::Assign {
                                    op: AssignOp::Assign,
                                    target,
                                    value,
                                } => (*target, Some(*value)),
                                other => (other, None),
                            };
                            out.push(ObjectPatternProp {
                                key: key_name,
                                computed: false,
                                value: self.expr_to_pattern(target)?,
                                default,
                                rest: false,
                            });
                        }
                        _ => return Err("解构目标只能是属性".to_string()),
                    }
                }
                Ok(Pattern::Object(out))
            }
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } => {
                // Default value in a nested pattern position.
                let inner = self.expr_to_pattern(*target)?;
                let _ = value;
                Ok(inner)
            }
            _ => Err("无效的解构目标".to_string()),
        }
    }

    fn parse_expression(&mut self) -> Result<Expr, String> {
        let first = self.parse_assignment()?;
        if !self.check(&Token::Comma) {
            return Ok(first);
        }
        let mut items = vec![first];
        while self.eat(&Token::Comma)? {
            items.push(self.parse_assignment()?);
        }
        Ok(Expr::Sequence(items))
    }

    fn parse_assignment(&mut self) -> Result<Expr, String> {
        if self.check(&Token::KwYield) {
            self.advance()?;
            if matches!(
                self.state.cur,
                Token::Semi
                    | Token::Comma
                    | Token::RParen
                    | Token::RBracket
                    | Token::RBrace
                    | Token::Colon
                    | Token::Eof
            ) || self.state.cur_line != self.state.last_line
            {
                return Ok(Expr::Yield(None));
            }
            if self.eat(&Token::Star)? {
                let value = self.parse_assignment()?;
                return Ok(Expr::YieldStar(Box::new(value)));
            }
            let value = self.parse_assignment()?;
            return Ok(Expr::Yield(Some(Box::new(value))));
        }
        if let Some(arrow) = self.try_parse_arrow()? {
            return Ok(arrow);
        }
        let left = self.parse_conditional()?;
        let op = match self.state.cur {
            Token::Assign => AssignOp::Assign,
            Token::PlusAssign => AssignOp::Add,
            Token::MinusAssign => AssignOp::Sub,
            Token::StarAssign => AssignOp::Mul,
            Token::SlashAssign => AssignOp::Div,
            Token::PercentAssign => AssignOp::Mod,
            Token::StarStarAssign => AssignOp::Pow,
            Token::ShlAssign => AssignOp::Shl,
            Token::ShrAssign => AssignOp::Shr,
            Token::UShrAssign => AssignOp::UShr,
            Token::AmpAssign => AssignOp::BitAnd,
            Token::PipeAssign => AssignOp::BitOr,
            Token::CaretAssign => AssignOp::BitXor,
            Token::AndAssign => AssignOp::And,
            Token::OrAssign => AssignOp::Or,
            Token::NullishAssign => AssignOp::Nullish,
            _ => return Ok(left),
        };
        match &left {
            Expr::Ident(_) | Expr::Member { .. } | Expr::Array(_) | Expr::Object(_) => {}
            _ => return self.err("赋值目标无效"),
        }
        self.advance()?;
        let value = self.parse_assignment()?;
        Ok(Expr::Assign {
            op,
            target: Box::new(left),
            value: Box::new(value),
        })
    }

    fn try_parse_arrow(&mut self) -> Result<Option<Expr>, String> {
        // `x => ...`
        if matches!(self.state.cur, Token::Ident(_))
            && self.lookahead(|t| matches!(t, Token::Arrow))?
        {
            let name = self.parse_binding_name()?;
            self.expect(&Token::Arrow, "'=>'")?;
            let body = self.parse_arrow_body()?;
            return Ok(Some(Expr::Arrow {
                params: vec![Param {
                    pattern: Pattern::Name(name),
                    default: None,
                    rest: false,
                }],
                body,
                is_async: false,
            }));
        }
        // `async x => ...` and `async (x) => ...`
        if self.is_ident("async") && !self.lookahead(|t| matches!(t, Token::LParen | Token::Assign))? {
            let state = self.snapshot();
            self.advance()?;
            if matches!(self.state.cur, Token::Ident(_))
                && self.lookahead(|t| matches!(t, Token::Arrow))?
            {
                let name = self.parse_binding_name()?;
                self.expect(&Token::Arrow, "'=>'")?;
                let body = self.parse_arrow_body()?;
                return Ok(Some(Expr::Arrow {
                    params: vec![Param {
                        pattern: Pattern::Name(name),
                        default: None,
                        rest: false,
                    }],
                    body,
                    is_async: true,
                }));
            }
            self.restore(state);
        }
        if self.is_ident("async") {
            let state = self.snapshot();
            self.advance()?;
            if self.check(&Token::LParen) {
                if let Ok(params) = self.parse_params() {
                    if self.check(&Token::Arrow) {
                        self.advance()?;
                        let body = self.parse_arrow_body()?;
                        return Ok(Some(Expr::Arrow {
                            params,
                            body,
                            is_async: true,
                        }));
                    }
                }
            }
            self.restore(state);
        }
        // `(params) => ...`
        if self.check(&Token::LParen) {
            let state = self.snapshot();
            if let Ok(params) = self.parse_params() {
                if self.check(&Token::Arrow) {
                    self.advance()?;
                    let body = self.parse_arrow_body()?;
                    return Ok(Some(Expr::Arrow {
                        params,
                        body,
                        is_async: false,
                    }));
                }
            }
            self.restore(state);
        }
        Ok(None)
    }

    fn parse_arrow_body(&mut self) -> Result<ArrowBody, String> {
        if self.check(&Token::LBrace) {
            self.advance()?;
            Ok(ArrowBody::Block(
                self.parse_statements(Some(Token::RBrace))?,
            ))
        } else {
            Ok(ArrowBody::Expr(Box::new(self.parse_assignment()?)))
        }
    }

    fn parse_conditional(&mut self) -> Result<Expr, String> {
        let test = self.parse_nullish()?;
        if self.eat(&Token::Question)? {
            let consequent = self.parse_assignment()?;
            self.expect(&Token::Colon, "':'")?;
            let alternate = self.parse_assignment()?;
            Ok(Expr::Conditional {
                test: Box::new(test),
                consequent: Box::new(consequent),
                alternate: Box::new(alternate),
            })
        } else {
            Ok(test)
        }
    }

    fn parse_nullish(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_or()?;
        while self.eat(&Token::Nullish)? {
            let right = self.parse_or()?;
            left = Expr::Logical {
                op: LogicalOp::Nullish,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while self.eat(&Token::OrOr)? {
            let right = self.parse_and()?;
            left = Expr::Logical {
                op: LogicalOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_binary(1)?;
        while self.eat(&Token::AndAnd)? {
            let right = self.parse_binary(1)?;
            left = Expr::Logical {
                op: LogicalOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn binary_op(&self) -> Option<(BinOp, u8, u8)> {
        let (op, prec, right_assoc) = match self.state.cur {
            Token::Pipe => (BinOp::BitOr, 1, false),
            Token::Caret => (BinOp::BitXor, 2, false),
            Token::Amp => (BinOp::BitAnd, 3, false),
            Token::EqEq => (BinOp::Eq, 4, false),
            Token::NotEq => (BinOp::Neq, 4, false),
            Token::StrictEq => (BinOp::StrictEq, 4, false),
            Token::StrictNeq => (BinOp::StrictNeq, 4, false),
            Token::Lt => (BinOp::Lt, 5, false),
            Token::Gt => (BinOp::Gt, 5, false),
            Token::Le => (BinOp::Le, 5, false),
            Token::Ge => (BinOp::Ge, 5, false),
            Token::KwInstanceof => (BinOp::InstanceOf, 5, false),
            Token::KwIn if !self.no_in => (BinOp::In, 5, false),
            Token::Shl => (BinOp::Shl, 6, false),
            Token::Shr => (BinOp::Shr, 6, false),
            Token::UShr => (BinOp::UShr, 6, false),
            Token::Plus => (BinOp::Add, 7, false),
            Token::Minus => (BinOp::Sub, 7, false),
            Token::Star => (BinOp::Mul, 8, false),
            Token::Slash => (BinOp::Div, 8, false),
            Token::Percent => (BinOp::Mod, 8, false),
            Token::StarStar => (BinOp::Pow, 9, true),
            _ => return None,
        };
        let l_bp = prec * 2;
        let r_bp = if right_assoc { l_bp } else { l_bp + 1 };
        Some((op, l_bp, r_bp))
    }

    fn parse_binary(&mut self, min_bp: u8) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        loop {
            let Some((op, l_bp, r_bp)) = self.binary_op() else {
                break;
            };
            if l_bp < min_bp {
                break;
            }
            self.advance()?;
            let right = self.parse_binary(r_bp)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        let op = match self.state.cur {
            Token::Bang => Some(UnaryOp::Not),
            Token::Tilde => Some(UnaryOp::BitNot),
            Token::Plus => Some(UnaryOp::Pos),
            Token::Minus => Some(UnaryOp::Neg),
            Token::KwTypeof => Some(UnaryOp::TypeOf),
            Token::KwVoid => Some(UnaryOp::Void),
            Token::KwDelete => Some(UnaryOp::Delete),
            _ => None,
        };
        if let Some(op) = op {
            self.advance()?;
            let arg = self.parse_unary()?;
            return Ok(Expr::Unary {
                op,
                arg: Box::new(arg),
            });
        }
        if matches!(self.state.cur, Token::PlusPlus | Token::MinusMinus) {
            let op = if self.check(&Token::PlusPlus) {
                UpdateOp::Inc
            } else {
                UpdateOp::Dec
            };
            self.advance()?;
            let arg = self.parse_unary()?;
            if !matches!(arg, Expr::Ident(_) | Expr::Member { .. }) {
                return self.err("自增/自减的目标无效");
            }
            return Ok(Expr::Update {
                op,
                prefix: true,
                arg: Box::new(arg),
            });
        }
        if self.is_ident("await")
            && !self.lookahead(|t| {
                matches!(
                    t,
                    Token::Assign
                        | Token::Semi
                        | Token::Comma
                        | Token::RParen
                        | Token::RBracket
                        | Token::RBrace
                        | Token::Eof
                )
            })?
        {
            self.advance()?;
            let value = self.parse_unary()?;
            return Ok(Expr::Await(Box::new(value)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let expr = self.parse_lhs()?;
        if self.state.cur_line == self.state.last_line {
            if self.check(&Token::PlusPlus) || self.check(&Token::MinusMinus) {
                let op = if self.check(&Token::PlusPlus) {
                    UpdateOp::Inc
                } else {
                    UpdateOp::Dec
                };
                if !matches!(expr, Expr::Ident(_) | Expr::Member { .. }) {
                    return self.err("自增/自减的目标无效");
                }
                self.advance()?;
                return Ok(Expr::Update {
                    op,
                    prefix: false,
                    arg: Box::new(expr),
                });
            }
        }
        Ok(expr)
    }

    fn parse_lhs(&mut self) -> Result<Expr, String> {
        let mut expr = if self.check(&Token::KwNew) {
            self.parse_new()?
        } else {
            self.parse_primary()?
        };
        loop {
            match &self.state.cur {
                Token::Dot => {
                    self.advance()?;
                    let name = match self.parse_property_key()? {
                        PropKey::Name(name) => name,
                        PropKey::Computed(_) => return self.err("'.' 后需要属性名"),
                    };
                    expr = Expr::Member {
                        object: Box::new(expr),
                        property: MemberProp::Name(name),
                        optional: false,
                    };
                }
                Token::LBracket => {
                    self.advance()?;
                    let key = self.parse_expression()?;
                    self.expect(&Token::RBracket, "']'")?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        property: MemberProp::Computed(Box::new(key)),
                        optional: false,
                    };
                }
                Token::LParen => {
                    let args = self.parse_arguments()?;
                    expr = Expr::Call {
                        callee: Box::new(expr),
                        args,
                        optional: false,
                    };
                }
                Token::QuestionDot => {
                    self.advance()?;
                    if self.eat(&Token::LBracket)? {
                        let key = self.parse_expression()?;
                        self.expect(&Token::RBracket, "']'")?;
                        expr = Expr::Member {
                            object: Box::new(expr),
                            property: MemberProp::Computed(Box::new(key)),
                            optional: true,
                        };
                    } else if self.check(&Token::LParen) {
                        let args = self.parse_arguments()?;
                        expr = Expr::Call {
                            callee: Box::new(expr),
                            args,
                            optional: true,
                        };
                    } else {
                        let name = match self.parse_property_key()? {
                            PropKey::Name(name) => name,
                            PropKey::Computed(_) => return self.err("'?.' 后需要属性名"),
                        };
                        expr = Expr::Member {
                            object: Box::new(expr),
                            property: MemberProp::Name(name),
                            optional: true,
                        };
                    }
                }
                Token::TemplateHead(_) => {
                    return self.err("不支持标签模板");
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_new(&mut self) -> Result<Expr, String> {
        self.expect(&Token::KwNew, "'new'")?;
        let mut callee = if self.check(&Token::KwNew) {
            self.parse_new()?
        } else {
            self.parse_primary()?
        };
        loop {
            match &self.state.cur {
                Token::Dot => {
                    self.advance()?;
                    let name = match self.parse_property_key()? {
                        PropKey::Name(name) => name,
                        PropKey::Computed(_) => return self.err("'.' 后需要属性名"),
                    };
                    callee = Expr::Member {
                        object: Box::new(callee),
                        property: MemberProp::Name(name),
                        optional: false,
                    };
                }
                Token::LBracket => {
                    self.advance()?;
                    let key = self.parse_expression()?;
                    self.expect(&Token::RBracket, "']'")?;
                    callee = Expr::Member {
                        object: Box::new(callee),
                        property: MemberProp::Computed(Box::new(key)),
                        optional: false,
                    };
                }
                _ => break,
            }
        }
        let args = if self.check(&Token::LParen) {
            self.parse_arguments()?
        } else {
            Vec::new()
        };
        Ok(Expr::New {
            callee: Box::new(callee),
            args,
        })
    }

    fn parse_arguments(&mut self) -> Result<Vec<CallArg>, String> {
        self.expect(&Token::LParen, "'('")?;
        let mut args = Vec::new();
        while !self.check(&Token::RParen) {
            if self.check(&Token::Eof) {
                return self.err("参数列表没有闭合");
            }
            if self.eat(&Token::Spread)? {
                args.push(CallArg::Spread(self.parse_assignment()?));
            } else {
                args.push(CallArg::Expr(self.parse_assignment()?));
            }
            if !self.eat(&Token::Comma)? {
                break;
            }
        }
        self.expect(&Token::RParen, "')'")?;
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match &self.state.cur {
            Token::Number(value) => {
                let value = *value;
                self.advance()?;
                Ok(Expr::Number(value))
            }
            Token::Str(text) => {
                let text = text.clone();
                self.advance()?;
                Ok(Expr::Str(text))
            }
            Token::TemplateHead(_) => self.parse_template(),
            Token::KwTrue => {
                self.advance()?;
                Ok(Expr::Bool(true))
            }
            Token::KwFalse => {
                self.advance()?;
                Ok(Expr::Bool(false))
            }
            Token::KwNull => {
                self.advance()?;
                Ok(Expr::Null)
            }
            Token::KwThis => {
                self.advance()?;
                Ok(Expr::This)
            }
            Token::KwSuper => {
                self.advance()?;
                Ok(Expr::Super)
            }
            Token::Ident(name) => {
                if name == "async" && self.lookahead(|t| matches!(t, Token::KwFunction))? {
                    self.advance()?;
                    return self.parse_function_expr(true);
                }
                let name = name.clone();
                self.advance()?;
                Ok(Expr::Ident(name))
            }
            Token::LParen => {
                self.advance()?;
                let expr = self.parse_expression()?;
                self.expect(&Token::RParen, "')'")?;
                Ok(expr)
            }
            Token::LBracket => self.parse_array_literal(),
            Token::LBrace => self.parse_object_literal(),
            Token::KwFunction => self.parse_function_expr(false),
            Token::KwClass => self.parse_class_expr(),
            Token::Slash | Token::SlashAssign => {
                let starts_with_equals = self.check(&Token::SlashAssign);
                let (pattern, flags) = self.state.lexer.read_regex(starts_with_equals)?;
                self.advance()?;
                Ok(Expr::Regex { pattern, flags })
            }
            _ => self.err(&format!("意外的 token {:?}", self.state.cur)),
        }
    }

    fn parse_template(&mut self) -> Result<Expr, String> {
        let head = match core::mem::replace(&mut self.state.cur, Token::Eof) {
            Token::TemplateHead(text) => text,
            _ => return self.err("内部解析错误：模板头缺失"),
        };
        let mut quasis = vec![head];
        let mut exprs = Vec::new();
        // The lexer stopped right after `${`; pull the first expression token.
        self.advance()?;
        loop {
            let expr = self.parse_expression()?;
            exprs.push(expr);
            if !self.check(&Token::RBrace) {
                return self.err("模板插值缺少 '}'");
            }
            let token = self.state.lexer.continue_template()?;
            self.state.last_line = self.state.cur_line;
            self.state.cur_line = self.state.lexer.line;
            self.state.cur = token;
            match &self.state.cur {
                Token::TemplateMiddle(text) => {
                    quasis.push(text.clone());
                    self.advance()?;
                }
                Token::TemplateTail(text) => {
                    quasis.push(text.clone());
                    self.advance()?;
                    break;
                }
                _ => return self.err("模板字符串解析失败"),
            }
        }
        Ok(Expr::Template { quasis, exprs })
    }

    fn parse_array_literal(&mut self) -> Result<Expr, String> {
        self.expect(&Token::LBracket, "'['")?;
        let mut elems = Vec::new();
        while !self.check(&Token::RBracket) {
            if self.check(&Token::Eof) {
                return self.err("数组字面量没有闭合");
            }
            if self.eat(&Token::Comma)? {
                elems.push(ArrayElem::Hole);
                continue;
            }
            if self.eat(&Token::Spread)? {
                elems.push(ArrayElem::Spread(self.parse_assignment()?));
            } else {
                elems.push(ArrayElem::Expr(self.parse_assignment()?));
            }
            if !self.eat(&Token::Comma)? {
                break;
            }
        }
        self.expect(&Token::RBracket, "']'")?;
        Ok(Expr::Array(elems))
    }

    fn parse_object_literal(&mut self) -> Result<Expr, String> {
        self.expect(&Token::LBrace, "'{'")?;
        let mut props = Vec::new();
        while !self.check(&Token::RBrace) {
            if self.check(&Token::Eof) {
                return self.err("对象字面量没有闭合");
            }
            if self.eat(&Token::Spread)? {
                props.push(ObjectProp::Spread(self.parse_assignment()?));
                if !self.eat(&Token::Comma)? {
                    break;
                }
                continue;
            }
            let mut kind = MethodKind::Method;
            let mut is_async = false;
            let mut is_generator = false;
            if (self.is_ident("get") || self.is_ident("set"))
                && !self.lookahead(|t| {
                    matches!(
                        t,
                        Token::Colon | Token::Comma | Token::RBrace | Token::LParen | Token::Assign
                    )
                })?
            {
                let is_get = self.is_ident("get");
                self.advance()?;
                kind = if is_get {
                    MethodKind::Get
                } else {
                    MethodKind::Set
                };
            } else if self.is_ident("async")
                && !self.lookahead(|t| {
                    matches!(
                        t,
                        Token::Colon | Token::Comma | Token::RBrace | Token::LParen | Token::Assign
                    )
                })?
            {
                self.advance()?;
                is_async = true;
            }
            if self.eat(&Token::Star)? {
                is_generator = true;
            }
            let key = self.parse_property_key()?;
            if self.check(&Token::LParen) {
                let name = match &key {
                    PropKey::Name(name) => Some(name.clone()),
                    PropKey::Computed(_) => None,
                };
                let params = self.parse_params()?;
                self.expect(&Token::LBrace, "'{'")?;
                let body = self.parse_statements(Some(Token::RBrace))?;
                let function = Box::new(Expr::Function {
                    name,
                    params,
                    body,
                    is_async,
                    is_generator,
                });
                match kind {
                    MethodKind::Get => props.push(ObjectProp::Get { key, function }),
                    MethodKind::Set => props.push(ObjectProp::Set { key, function }),
                    _ => props.push(ObjectProp::Method { key, function }),
                }
            } else if self.eat(&Token::Colon)? {
                let value = self.parse_assignment()?;
                props.push(ObjectProp::Init { key, value });
            } else {
                let name = match &key {
                    PropKey::Name(name) => name.clone(),
                    PropKey::Computed(_) => return self.err("计算属性缺少冒号"),
                };
                let value = if self.eat(&Token::Assign)? {
                    let default = self.parse_assignment()?;
                    Expr::Assign {
                        op: AssignOp::Assign,
                        target: Box::new(Expr::Ident(name.clone())),
                        value: Box::new(default),
                    }
                } else {
                    Expr::Ident(name)
                };
                props.push(ObjectProp::Init { key, value });
            }
            if !self.eat(&Token::Comma)? {
                break;
            }
        }
        self.expect(&Token::RBrace, "'}'")?;
        Ok(Expr::Object(props))
    }

    fn parse_function_expr(&mut self, is_async: bool) -> Result<Expr, String> {
        self.expect(&Token::KwFunction, "'function'")?;
        let is_generator = self.eat(&Token::Star)?;
        let name = if let Token::Ident(_) = &self.state.cur {
            Some(self.parse_binding_name()?)
        } else {
            None
        };
        let params = self.parse_params()?;
        self.expect(&Token::LBrace, "'{'")?;
        let body = self.parse_statements(Some(Token::RBrace))?;
        Ok(Expr::Function {
            name,
            params,
            body,
            is_async,
            is_generator,
        })
    }

    fn parse_class_expr(&mut self) -> Result<Expr, String> {
        self.expect(&Token::KwClass, "'class'")?;
        let name = if let Token::Ident(_) = &self.state.cur {
            Some(self.parse_binding_name()?)
        } else {
            None
        };
        let super_class = if self.eat(&Token::KwExtends)? {
            Some(Box::new(self.parse_lhs()?))
        } else {
            None
        };
        let methods = self.parse_class_body()?;
        Ok(Expr::Class {
            name,
            super_class,
            methods,
        })
    }
}
