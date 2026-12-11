//! Yaoyan parser: sentences to a small statement/expression tree.
//!
//! Every sentence is a fixed Chinese pattern and ends with `。`; blocks open
//! with `：` and close with `至此 。`, task definitions close with `办 毕 。`.
//! There are no braces, semicolons, parentheses or equals signs: the shape of a
//! sentence carries the meaning, exactly like the prose the language imitates.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::compiler::CompileError;
use crate::lexer::{Keyword, Token, TokenKind, tokenize};
use crate::numeral::parse_number;

#[derive(Clone, Debug)]
pub(crate) enum UnOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Debug)]
pub(crate) enum Callee {
    Name(String),
    Member { base: String, name: String },
}

#[derive(Clone, Debug)]
pub(crate) enum Expr {
    Int(i64),
    Str(String),
    Var(String),
    Member {
        base: String,
        name: String,
    },
    /// `造 点 ， 横 三 ， 纵 四` and `造 形 之 点 ， 横 三 ， 纵 四`
    Record {
        /// The imported module that declares the record, if any.
        module: Option<String>,
        name: String,
        fields: Vec<(String, Expr)>,
    },
    Call {
        callee: Callee,
        args: Vec<Expr>,
    },
    Unary {
        op: UnOp,
        rhs: Box<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// `未定`: neither true nor false.
    Unsure,
}

impl Expr {
    fn binary(op: BinOp, lhs: Expr, rhs: Expr) -> Expr {
        Expr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Stmt {
    Value {
        name: String,
        value: Expr,
    },
    Assign {
        name: String,
        value: Expr,
    },
    /// `改 甲 之 横 为 五 。`
    AssignField {
        base: String,
        field: String,
        value: Expr,
    },
    Say(Expr),
    Expr(Expr),
    Give(Expr),
    When {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    LoopWhile {
        cond: Expr,
        body: Vec<Stmt>,
    },
    /// `试 ： … 倘若 失 以 因 ： … 至此 。`
    Attempt {
        body: Vec<Stmt>,
        catch_name: String,
        catch_body: Vec<Stmt>,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum Item {
    Import {
        path: String,
        alias: String,
    },
    /// `物 点 有 横 、 纵 。`
    Record {
        name: String,
        fields: Vec<String>,
        shared: bool,
    },
    Value {
        name: String,
        value: Expr,
        shared: bool,
    },
    Task {
        name: String,
        params: Vec<String>,
        body: Vec<Stmt>,
        shared: bool,
    },
    Stmt(Stmt),
}

#[derive(Clone, Debug)]
pub(crate) struct Source {
    pub items: Vec<Item>,
}

pub(crate) fn parse(source: &str) -> Result<Source, CompileError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser { tokens, pos: 0 };
    parser.parse_source()
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn parse_source(&mut self) -> Result<Source, CompileError> {
        let mut items = Vec::new();
        while !self.at_eof() {
            items.push(self.parse_item()?);
        }
        Ok(Source { items })
    }

    fn parse_item(&mut self) -> Result<Item, CompileError> {
        let shared = self.eat_keyword(Keyword::Waichuan);
        if self.at_keyword(Keyword::Qu) {
            if shared {
                return Err(self.error("`外传` 不能修饰 `取`"));
            }
            return self.parse_import();
        }
        if self.at_keyword(Keyword::Wu) {
            return self.parse_record(shared);
        }
        if self.at_keyword(Keyword::Li) {
            let (name, params) = self.parse_task_head()?;
            let body = self.parse_block()?;
            self.expect_keyword(Keyword::Ban, "做法正文之后需要 `办 毕`")?;
            self.expect_keyword(Keyword::Bi, "做法正文之后需要 `办 毕`")?;
            self.expect_punct('。')?;
            return Ok(Item::Task {
                name,
                params,
                body,
                shared,
            });
        }
        if self.at_keyword(Keyword::Ding) {
            let (name, value) = self.parse_definition()?;
            Ok(Item::Value {
                name,
                value,
                shared,
            })
        } else {
            if shared {
                return Err(self.error("`外传` 只能修饰 `立` 或 `定`"));
            }
            Ok(Item::Stmt(self.parse_stmt()?))
        }
    }

    /// `定 名字 为 表达式 。`
    fn parse_definition(&mut self) -> Result<(String, Expr), CompileError> {
        self.expect_keyword(Keyword::Ding, "需要 `定`")?;
        let name = self.expect_name()?;
        self.expect_keyword(Keyword::Wei, "名字之后需要 `为`")?;
        let value = self.parse_expr()?;
        self.expect_punct('。')?;
        Ok((name, value))
    }

    /// `取 「路径」 之 书 为 名字 。`
    fn parse_import(&mut self) -> Result<Item, CompileError> {
        self.expect_keyword(Keyword::Qu, "需要 `取`")?;
        let path = match self.peek().kind.clone() {
            TokenKind::Text(path) => {
                self.next();
                path
            }
            _ => {
                return Err(self.error("`取` 之后需要写在 `「」` 里的书名"));
            }
        };
        self.expect_keyword(Keyword::Zhi, "书名之后需要 `之`")?;
        self.expect_keyword(Keyword::Shu, "书名之后需要 `之 书`")?;
        self.expect_keyword(Keyword::Wei, "`之 书` 之后需要 `为`")?;
        let alias = self.expect_name()?;
        self.expect_punct('。')?;
        Ok(Item::Import { path, alias })
    }

    /// `物 点 有 横 、 纵 。`
    fn parse_record(&mut self, shared: bool) -> Result<Item, CompileError> {
        self.expect_keyword(Keyword::Wu, "需要 `物`")?;
        let name = self.expect_name()?;
        self.expect_keyword(Keyword::You, "物名之后需要 `有`")?;
        let mut fields = Vec::new();
        loop {
            fields.push(self.expect_name()?);
            if !self.eat_punct('、') {
                break;
            }
        }
        self.expect_punct('。')?;
        Ok(Item::Record {
            name,
            fields,
            shared,
        })
    }

    /// `立 名字 之 事 ， 需 甲 、 乙 ， 如此 办 ：`
    fn parse_task_head(&mut self) -> Result<(String, Vec<String>), CompileError> {
        self.expect_keyword(Keyword::Li, "需要 `立`")?;
        let name = self.expect_name()?;
        self.expect_keyword(Keyword::Zhi, "名字之后需要 `之 事`")?;
        self.expect_keyword(Keyword::Shishi, "名字之后需要 `之 事`")?;
        self.expect_punct('，')?;
        let mut params = Vec::new();
        if self.eat_keyword(Keyword::Xu) {
            loop {
                params.push(self.expect_name()?);
                if !self.eat_punct('、') {
                    break;
                }
            }
            self.expect_punct('，')?;
        }
        self.expect_keyword(Keyword::Ruci, "做法开头需要 `如此 办`")?;
        self.expect_keyword(Keyword::Ban, "做法开头需要 `如此 办`")?;
        self.expect_punct('：')?;
        Ok((name, params))
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, CompileError> {
        let mut body = Vec::new();
        loop {
            if self.at_keyword(Keyword::Fouze)
                || self.at_keyword(Keyword::Zhici)
                || self.at_keyword(Keyword::Ban)
                || self.at_caught_failure()
            {
                break;
            }
            if self.at_eof() {
                return Err(self.error("这一段没有收尾，缺少 `至此` 或 `办 毕`"));
            }
            body.push(self.parse_stmt()?);
        }
        Ok(body)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, CompileError> {
        if self.at_keyword(Keyword::Ding) {
            let (name, value) = self.parse_definition()?;
            return Ok(Stmt::Value { name, value });
        }
        if self.eat_keyword(Keyword::Gai) {
            let name = self.expect_name()?;
            if self.eat_keyword(Keyword::Zhi) {
                let field = self.expect_name()?;
                self.expect_keyword(Keyword::Wei, "字段名之后需要 `为`")?;
                let value = self.parse_expr()?;
                self.expect_punct('。')?;
                return Ok(Stmt::AssignField {
                    base: name,
                    field,
                    value,
                });
            }
            self.expect_keyword(Keyword::Wei, "名字之后需要 `为`")?;
            let value = self.parse_expr()?;
            self.expect_punct('。')?;
            return Ok(Stmt::Assign { name, value });
        }
        if self.eat_keyword(Keyword::Yan) {
            let value = self.parse_expr()?;
            self.expect_punct('。')?;
            return Ok(Stmt::Say(value));
        }
        if self.eat_keyword(Keyword::Da) {
            self.expect_keyword(Keyword::Yi, "`答` 之后需要 `以`")?;
            let value = self.parse_expr()?;
            self.expect_punct('。')?;
            return Ok(Stmt::Give(value));
        }
        if self.at_keyword(Keyword::Tangruo) {
            return self.parse_when();
        }
        if self.at_keyword(Keyword::Shitan) {
            return self.parse_attempt();
        }
        if self.at_keyword(Keyword::Danfan) {
            return self.parse_loop();
        }
        if self.at_keyword(Keyword::Li) {
            return Err(self.error("`立` 只能写在最外层"));
        }
        if self.at_keyword(Keyword::Qu) {
            return Err(self.error("`取` 只能写在最外层"));
        }
        if self.at_keyword(Keyword::Wu) {
            return Err(self.error("`物` 只能写在最外层"));
        }
        let value = self.parse_expr()?;
        self.expect_punct('。')?;
        Ok(Stmt::Expr(value))
    }

    fn parse_when(&mut self) -> Result<Stmt, CompileError> {
        self.expect_keyword(Keyword::Tangruo, "需要 `倘若`")?;
        let cond = self.parse_expr()?;
        self.expect_punct('：')?;
        let then_body = self.parse_block()?;
        let else_body = if self.eat_keyword(Keyword::Fouze) {
            self.expect_punct('：')?;
            self.parse_block()?
        } else {
            Vec::new()
        };
        self.expect_keyword(Keyword::Zhici, "需要 `至此` 结束 `倘若`")?;
        self.expect_punct('。')?;
        Ok(Stmt::When {
            cond,
            then_body,
            else_body,
        })
    }

    /// `试 ： … 倘若 失 以 因 ： … 至此 。`
    fn parse_attempt(&mut self) -> Result<Stmt, CompileError> {
        self.expect_keyword(Keyword::Shitan, "需要 `试`")?;
        self.expect_punct('：')?;
        let body = self.parse_block()?;
        self.expect_keyword(Keyword::Tangruo, "`试` 的正文之后需要 `倘若 失`")?;
        self.expect_keyword(Keyword::Shibai, "`试` 的正文之后需要 `倘若 失`")?;
        self.expect_keyword(Keyword::Yi, "`失` 之后需要 `以`")?;
        let catch_name = self.expect_name()?;
        self.expect_punct('：')?;
        let catch_body = self.parse_block()?;
        self.expect_keyword(Keyword::Zhici, "需要 `至此` 结束 `试`")?;
        self.expect_punct('。')?;
        Ok(Stmt::Attempt {
            body,
            catch_name,
            catch_body,
        })
    }

    /// `但凡 条件 尚 立 ， 便 反复 如此 ： … 至此 。`
    fn parse_loop(&mut self) -> Result<Stmt, CompileError> {
        self.expect_keyword(Keyword::Danfan, "需要 `但凡`")?;
        let cond = self.parse_expr()?;
        self.expect_keyword(Keyword::Shang, "条件之后需要 `尚 立`")?;
        self.expect_keyword(Keyword::Li, "条件之后需要 `尚 立`")?;
        self.expect_punct('，')?;
        self.expect_keyword(Keyword::Bian, "`，` 之后需要 `便`")?;
        self.expect_keyword(Keyword::Fanfu, "`便` 之后需要 `反复`")?;
        self.expect_keyword(Keyword::Ruci, "`反复` 之后需要 `如此`")?;
        self.expect_punct('：')?;
        let body = self.parse_block()?;
        self.expect_keyword(Keyword::Zhici, "需要 `至此` 结束循环")?;
        self.expect_punct('。')?;
        Ok(Stmt::LoopWhile { cond, body })
    }

    fn parse_expr(&mut self) -> Result<Expr, CompileError> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_and()?;
        while self.eat_keyword(Keyword::Huo) {
            let rhs = self.parse_and()?;
            expr = Expr::binary(BinOp::Or, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_and(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_bit_or()?;
        while self.eat_keyword(Keyword::Qie) {
            let rhs = self.parse_bit_or()?;
            expr = Expr::binary(BinOp::And, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_bit_or(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_bit_xor()?;
        while self.eat_keyword(Keyword::BitOr) {
            let rhs = self.parse_bit_xor()?;
            expr = Expr::binary(BinOp::BitOr, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_bit_xor(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_bit_and()?;
        while self.eat_keyword(Keyword::BitXor) {
            let rhs = self.parse_bit_and()?;
            expr = Expr::binary(BinOp::BitXor, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_bit_and(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_equality()?;
        while self.eat_keyword(Keyword::BitAnd) {
            let rhs = self.parse_equality()?;
            expr = Expr::binary(BinOp::BitAnd, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_equality(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_comparison()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Keyword(Keyword::Dengyu) => BinOp::Eq,
                TokenKind::Keyword(Keyword::Budengyu) => BinOp::Ne,
                _ => break,
            };
            self.next();
            let rhs = self.parse_comparison()?;
            expr = Expr::binary(op, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_comparison(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_shift()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Keyword(Keyword::Xiaoyu) => BinOp::Lt,
                TokenKind::Keyword(Keyword::Budayu) => BinOp::Le,
                TokenKind::Keyword(Keyword::Dayu) => BinOp::Gt,
                TokenKind::Keyword(Keyword::Buxiaoyu) => BinOp::Ge,
                _ => break,
            };
            self.next();
            let rhs = self.parse_shift()?;
            expr = Expr::binary(op, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_shift(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_additive()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Keyword(Keyword::Shl) => BinOp::Shl,
                TokenKind::Keyword(Keyword::Shr) => BinOp::Shr,
                _ => break,
            };
            self.next();
            let rhs = self.parse_additive()?;
            expr = Expr::binary(op, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_additive(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_multiplicative()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Keyword(Keyword::Jia) => BinOp::Add,
                TokenKind::Keyword(Keyword::Jian) => BinOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_multiplicative()?;
            expr = Expr::binary(op, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, CompileError> {
        let mut expr = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Keyword(Keyword::Cheng) => BinOp::Mul,
                TokenKind::Keyword(Keyword::Chuyi) => BinOp::Div,
                TokenKind::Keyword(Keyword::Quyu) => BinOp::Mod,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            expr = Expr::binary(op, expr, rhs);
        }
        Ok(expr)
    }

    fn parse_unary(&mut self) -> Result<Expr, CompileError> {
        if self.eat_keyword(Keyword::Fei) {
            return Ok(Expr::Unary {
                op: UnOp::Not,
                rhs: Box::new(self.parse_unary()?),
            });
        }
        if self.eat_keyword(Keyword::BitNot) {
            return Ok(Expr::Unary {
                op: UnOp::BitNot,
                rhs: Box::new(self.parse_unary()?),
            });
        }
        if self.eat_keyword(Keyword::Fu) {
            return Ok(Expr::Unary {
                op: UnOp::Neg,
                rhs: Box::new(self.parse_unary()?),
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, CompileError> {
        let expr = self.parse_primary()?;
        if self.eat_keyword(Keyword::Zhi) {
            let Expr::Var(base) = expr else {
                return Err(self.error("`之` 之前只能写模块的名字"));
            };
            let name = self.expect_name()?;
            if self.at_keyword(Keyword::Zhi) {
                return Err(self.error("成员访问只支持一层"));
            }
            return Ok(Expr::Member { base, name });
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, CompileError> {
        if self.at_keyword(Keyword::Zao) {
            return self.parse_record_value();
        }
        if self.at_keyword(Keyword::Yi) {
            return self.parse_call_with_args();
        }
        if self.at_keyword(Keyword::Wen) {
            return self.parse_bare_call();
        }
        match self.peek().kind.clone() {
            TokenKind::Number(text) => {
                self.next();
                let value = parse_number(&text)
                    .ok_or_else(|| self.error_at_previous(format!("无法识别的数字 `{text}`")))?;
                Ok(Expr::Int(value))
            }
            TokenKind::Text(text) => {
                self.next();
                Ok(Expr::Str(text))
            }
            TokenKind::Name(name) => {
                self.next();
                Ok(Expr::Var(name))
            }
            TokenKind::Keyword(Keyword::Weiding) => {
                self.next();
                Ok(Expr::Unsure)
            }
            TokenKind::Keyword(Keyword::Shi) => {
                self.next();
                Ok(Expr::Int(1))
            }
            TokenKind::Keyword(Keyword::Fou) => {
                self.next();
                Ok(Expr::Int(0))
            }
            _ => Err(self.error("这里需要一个值")),
        }
    }

    /// `造 点 ， 横 三 ， 纵 四` — fields are named and come in declared order.
    /// `造 形 之 点 ， …` builds a record another module exported.
    fn parse_record_value(&mut self) -> Result<Expr, CompileError> {
        self.expect_keyword(Keyword::Zao, "需要 `造`")?;
        let first = self.expect_name()?;
        let (module, name) = if self.eat_keyword(Keyword::Zhi) {
            (Some(first), self.expect_name()?)
        } else {
            (None, first)
        };
        if self.at_keyword(Keyword::Zhi) {
            return Err(self.error("成员访问只支持一层"));
        }
        let mut fields = Vec::new();
        while self.eat_punct('，') {
            let field = self.expect_name()?;
            let value = self.parse_expr()?;
            fields.push((field, value));
        }
        Ok(Expr::Record {
            module,
            name,
            fields,
        })
    }

    /// `以 式 、 式 问 名字` — hand the values to a task.
    fn parse_call_with_args(&mut self) -> Result<Expr, CompileError> {
        self.expect_keyword(Keyword::Yi, "需要 `以`")?;
        let mut args = Vec::new();
        loop {
            args.push(self.parse_expr()?);
            if !self.eat_punct('、') {
                break;
            }
        }
        self.expect_keyword(Keyword::Wen, "参数之后需要 `问`")?;
        let callee = self.parse_callee()?;
        Ok(Expr::Call { callee, args })
    }

    /// `问 名字` — call a task that needs no arguments.
    fn parse_bare_call(&mut self) -> Result<Expr, CompileError> {
        self.expect_keyword(Keyword::Wen, "需要 `问`")?;
        let callee = self.parse_callee()?;
        Ok(Expr::Call {
            callee,
            args: Vec::new(),
        })
    }

    fn parse_callee(&mut self) -> Result<Callee, CompileError> {
        let first = self.expect_name()?;
        if !self.eat_keyword(Keyword::Zhi) {
            return Ok(Callee::Name(first));
        }
        let name = self.expect_name()?;
        if self.at_keyword(Keyword::Zhi) {
            return Err(self.error("成员访问只支持一层"));
        }
        Ok(Callee::Member {
            base: first,
            name,
        })
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn next(&mut self) -> Token {
        let token = self.peek().clone();
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        token
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn at_keyword(&self, keyword: Keyword) -> bool {
        matches!(self.peek().kind, TokenKind::Keyword(found) if found == keyword)
    }

    /// Whether the next tokens open a `倘若 失 以 …` catch clause.
    fn at_caught_failure(&self) -> bool {
        if !self.at_keyword(Keyword::Tangruo) {
            return false;
        }
        matches!(
            self.tokens.get(self.pos + 1).map(|token| &token.kind),
            Some(TokenKind::Keyword(Keyword::Shibai))
        )
    }

    fn eat_keyword(&mut self, keyword: Keyword) -> bool {
        if self.at_keyword(keyword) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_punct(&mut self, character: char) -> bool {
        if matches!(self.peek().kind, TokenKind::Punct(found) if found == character) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, character: char) -> Result<(), CompileError> {
        if self.eat_punct(character) {
            Ok(())
        } else {
            Err(self.error(format!("这里需要 `{character}`")))
        }
    }

    fn expect_keyword(
        &mut self,
        keyword: Keyword,
        message: &'static str,
    ) -> Result<(), CompileError> {
        if self.eat_keyword(keyword) {
            Ok(())
        } else {
            Err(self.error(String::from(message)))
        }
    }

    fn expect_name(&mut self) -> Result<String, CompileError> {
        match self.peek().kind.clone() {
            TokenKind::Name(name) => {
                self.next();
                Ok(name)
            }
            TokenKind::Keyword(keyword) => Err(self.error(format!(
                "`{}` 是关键字，不能当作名字",
                keyword.word()
            ))),
            _ => Err(self.error("这里需要一个名字")),
        }
    }

    fn error(&self, message: impl Into<String>) -> CompileError {
        let token = self.peek();
        CompileError::at(token.line, token.column, message.into())
    }

    fn error_at_previous(&self, message: impl Into<String>) -> CompileError {
        let token = &self.tokens[self.pos.saturating_sub(1).min(self.tokens.len() - 1)];
        CompileError::at(token.line, token.column, message.into())
    }
}
