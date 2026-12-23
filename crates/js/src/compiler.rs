//! AST-to-bytecode compiler.
//!
//! Each function compiles into its own [`Chunk`] embedded as a constant of the
//! enclosing chunk. Scopes become explicit `PushEnv`/`PopEnv` pairs, hoisted
//! `var` and function declarations are emitted as a prologue, and abrupt
//! completions that cross a `try` use `JumpAbrupt`/`Return` so the VM can run
//! pending `finally` blocks before the jump or return completes.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::ast::*;
use crate::bytecode::*;

pub fn compile_program(program: &Program) -> Result<Rc<Chunk>, String> {
    let mut compiler = Compiler::new(true);
    compiler.compile_script_body(&program.body)?;
    compiler.emit(Op::Return);
    Ok(Rc::new(compiler.chunk))
}

struct TargetCtx {
    label: Option<String>,
    breakable: bool,
    allow_continue: bool,
    breaks: Vec<usize>,
    continues: Vec<usize>,
    break_env: usize,
    continue_env: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BindMode {
    Init,
    Assign,
}

pub struct Compiler {
    chunk: Chunk,
    line: u32,
    env_depth: usize,
    targets: Vec<TargetCtx>,
    try_depth: usize,
    temp_counter: u32,
}

impl Compiler {
    fn new(is_script: bool) -> Self {
        Compiler {
            chunk: Chunk::new(is_script),
            line: 0,
            env_depth: 0,
            targets: Vec::new(),
            try_depth: 0,
            temp_counter: 0,
        }
    }

    fn emit(&mut self, op: Op) -> usize {
        self.chunk.emit(op, self.line)
    }

    fn here(&self) -> u32 {
        self.chunk.here()
    }

    fn patch(&mut self, at: usize, target: u32) {
        self.chunk.patch(at, target);
    }

    fn emit_jump(&mut self, op: Op) -> usize {
        self.emit(op)
    }

    fn emit_str(&mut self, text: &str) {
        let index = self.chunk.string(text);
        self.emit(Op::Const(index));
    }

    fn emit_number(&mut self, value: f64) {
        let index = self.chunk.constant(Constant::Number(value));
        self.emit(Op::Const(index));
    }

    fn compile_script_body(&mut self, body: &[Stmt]) -> Result<(), String> {
        self.hoist(body)?;
        let count = body.len();
        let mut left_value = false;
        for (index, stmt) in body.iter().enumerate() {
            let is_last = index + 1 == count;
            if is_last {
                if let Stmt::Expr(expr) = stmt {
                    self.compile_expr(expr)?;
                    left_value = true;
                    continue;
                }
            }
            self.compile_stmt(stmt)?;
        }
        if !left_value {
            self.emit(Op::Undefined);
        }
        Ok(())
    }

    fn hoist(&mut self, body: &[Stmt]) -> Result<(), String> {
        let mut vars: Vec<String> = Vec::new();
        let mut functions: Vec<&FunctionDecl> = Vec::new();
        collect_hoisted(body, &mut vars, &mut functions);
        for name in &vars {
            let index = self.chunk.string(name);
            self.emit(Op::DeclareVar(index));
        }
        for function in functions {
            let template = self.make_function(
                function.name.clone(),
                function.params.clone(),
                &function.body,
                false,
                false,
                false,
                true,
                function.is_async,
                function.is_generator,
            )?;
            let constant = self.chunk.constant(Constant::Func(template));
            self.emit(Op::Closure(constant));
            let index = self.chunk.string(&function.name);
            self.emit(Op::InitVar(index));
            self.emit(Op::Pop);
        }
        Ok(())
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), String> {
        match stmt {
            Stmt::Empty => Ok(()),
            Stmt::Expr(expr) => {
                self.compile_expr(expr)?;
                self.emit(Op::Pop);
                Ok(())
            }
            Stmt::VarDecl { kind, decls } => {
                for decl in decls {
                    match kind {
                        VarKind::Var => {
                            if let Some(init) = &decl.init {
                                self.compile_expr(init)?;
                                self.bind_pattern(&decl.pattern, BindMode::Assign)?;
                            }
                        }
                        VarKind::Let | VarKind::Const => {
                            if let Some(init) = &decl.init {
                                self.compile_expr(init)?;
                            } else {
                                self.emit(Op::Undefined);
                            }
                            self.bind_pattern(&decl.pattern, BindMode::Init)?;
                        }
                    }
                }
                Ok(())
            }
            Stmt::FunctionDecl(_) => Ok(()),
            Stmt::ClassDecl(decl) => {
                self.compile_class(Some(&decl.name), decl.super_class.as_ref(), &decl.methods)?;
                let index = self.chunk.string(&decl.name);
                self.emit(Op::InitVar(index));
                self.emit(Op::Pop);
                Ok(())
            }
            Stmt::Return(value) => {
                if let Some(value) = value {
                    self.compile_expr(value)?;
                } else {
                    self.emit(Op::Undefined);
                }
                self.emit(Op::Return);
                Ok(())
            }
            Stmt::If {
                test,
                consequent,
                alternate,
            } => {
                self.compile_expr(test)?;
                let jump_else = self.emit_jump(Op::JumpIfFalse(0));
                self.compile_stmt(consequent)?;
                if let Some(alternate) = alternate {
                    let jump_end = self.emit_jump(Op::Jump(0));
                    let else_at = self.here();
                    self.patch(jump_else, else_at);
                    self.compile_stmt(alternate)?;
                    let end = self.here();
                    self.patch(jump_end, end);
                } else {
                    let end = self.here();
                    self.patch(jump_else, end);
                }
                Ok(())
            }
            Stmt::Block(statements) => self.compile_block(statements),
            Stmt::While { test, body } => self.compile_while(None, test, body),
            Stmt::DoWhile { body, test } => self.compile_do_while(None, body, test),
            Stmt::For {
                init,
                test,
                update,
                body,
            } => self.compile_for(None, init.as_ref(), test.as_ref(), update.as_ref(), body),
            Stmt::ForIn { left, right, body } => {
                self.compile_for_in_of(None, left, right, body, false)
            }
            Stmt::ForOf { left, right, body } => {
                self.compile_for_in_of(None, left, right, body, true)
            }
            Stmt::Switch {
                discriminant,
                cases,
            } => self.compile_switch(None, discriminant, cases),
            Stmt::Break(label) => self.emit_break(label.as_deref()),
            Stmt::Continue(label) => self.emit_continue(label.as_deref()),
            Stmt::Throw(value) => {
                self.compile_expr(value)?;
                self.emit(Op::Throw);
                Ok(())
            }
            Stmt::Try {
                block,
                catch,
                finally,
            } => self.compile_try(block, catch.as_ref(), finally.as_deref()),
            Stmt::Labeled { label, body } => match &**body {
                Stmt::While { test, body } => self.compile_while(Some(label.clone()), test, body),
                Stmt::DoWhile { body, test } => {
                    self.compile_do_while(Some(label.clone()), body, test)
                }
                Stmt::For {
                    init,
                    test,
                    update,
                    body,
                } => self.compile_for(
                    Some(label.clone()),
                    init.as_ref(),
                    test.as_ref(),
                    update.as_ref(),
                    body,
                ),
                Stmt::ForIn { left, right, body } => {
                    self.compile_for_in_of(Some(label.clone()), left, right, body, false)
                }
                Stmt::ForOf { left, right, body } => {
                    self.compile_for_in_of(Some(label.clone()), left, right, body, true)
                }
                Stmt::Switch {
                    discriminant,
                    cases,
                } => self.compile_switch(Some(label.clone()), discriminant, cases),
                other => {
                    self.targets.push(TargetCtx {
                        label: Some(label.clone()),
                        breakable: true,
                        allow_continue: false,
                        breaks: Vec::new(),
                        continues: Vec::new(),
                        break_env: self.env_depth,
                        continue_env: self.env_depth,
                    });
                    self.compile_stmt(other)?;
                    let end = self.here();
                    let context = self.targets.pop().unwrap();
                    for jump in context.breaks {
                        self.patch(jump, end);
                    }
                    Ok(())
                }
            },
        }
    }

    fn compile_block(&mut self, statements: &[Stmt]) -> Result<(), String> {
        self.emit(Op::PushEnv);
        self.env_depth += 1;
        for stmt in statements {
            self.compile_stmt(stmt)?;
        }
        self.env_depth -= 1;
        self.emit(Op::PopEnv);
        Ok(())
    }

    fn find_target(&self, label: Option<&str>, is_continue: bool) -> Result<usize, String> {
        for (index, target) in self.targets.iter().enumerate().rev() {
            match label {
                Some(name) => {
                    if target.label.as_deref() == Some(name)
                        && (!is_continue || target.allow_continue)
                    {
                        return Ok(index);
                    }
                }
                None => {
                    if is_continue {
                        if target.allow_continue {
                            return Ok(index);
                        }
                    } else if target.breakable {
                        return Ok(index);
                    }
                }
            }
        }
        Err(if is_continue {
            "continue 不在循环中".to_string()
        } else {
            "break 不在循环或 switch 中".to_string()
        })
    }

    fn emit_break(&mut self, label: Option<&str>) -> Result<(), String> {
        let index = self.find_target(label, false)?;
        let target_env = self.targets[index].break_env;
        let pops = self.env_depth.saturating_sub(target_env);
        for _ in 0..pops {
            self.emit(Op::PopEnv);
        }
        let op = if self.try_depth > 0 {
            Op::JumpAbrupt(0)
        } else {
            Op::Jump(0)
        };
        let jump = self.emit(op);
        self.targets[index].breaks.push(jump);
        Ok(())
    }

    fn emit_continue(&mut self, label: Option<&str>) -> Result<(), String> {
        let index = self.find_target(label, true)?;
        let target_env = self.targets[index].continue_env;
        let pops = self.env_depth.saturating_sub(target_env);
        for _ in 0..pops {
            self.emit(Op::PopEnv);
        }
        let op = if self.try_depth > 0 {
            Op::JumpAbrupt(0)
        } else {
            Op::Jump(0)
        };
        let jump = self.emit(op);
        self.targets[index].continues.push(jump);
        Ok(())
    }

    fn compile_while(
        &mut self,
        label: Option<String>,
        test: &Expr,
        body: &Stmt,
    ) -> Result<(), String> {
        let start = self.here();
        self.compile_expr(test)?;
        let jump_end = self.emit_jump(Op::JumpIfFalse(0));
        self.targets.push(TargetCtx {
            label,
            breakable: true,
            allow_continue: true,
            breaks: Vec::new(),
            continues: Vec::new(),
            break_env: self.env_depth,
            continue_env: self.env_depth,
        });
        self.compile_stmt(body)?;
        self.emit(Op::Jump(start));
        let end = self.here();
        self.patch(jump_end, end);
        let context = self.targets.pop().unwrap();
        for jump in context.continues {
            self.patch(jump, start);
        }
        for jump in context.breaks {
            self.patch(jump, end);
        }
        Ok(())
    }

    fn compile_do_while(
        &mut self,
        label: Option<String>,
        body: &Stmt,
        test: &Expr,
    ) -> Result<(), String> {
        let start = self.here();
        self.targets.push(TargetCtx {
            label,
            breakable: true,
            allow_continue: true,
            breaks: Vec::new(),
            continues: Vec::new(),
            break_env: self.env_depth,
            continue_env: self.env_depth,
        });
        self.compile_stmt(body)?;
        let continue_at = self.here();
        self.compile_expr(test)?;
        self.emit(Op::JumpIfTrue(start));
        let end = self.here();
        let context = self.targets.pop().unwrap();
        for jump in context.continues {
            self.patch(jump, continue_at);
        }
        for jump in context.breaks {
            self.patch(jump, end);
        }
        Ok(())
    }

    fn compile_for(
        &mut self,
        label: Option<String>,
        init: Option<&ForInit>,
        test: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
    ) -> Result<(), String> {
        let loop_env = matches!(
            init,
            Some(ForInit::VarDecl {
                kind: VarKind::Let | VarKind::Const,
                ..
            })
        );
        if loop_env {
            self.emit(Op::PushEnv);
            self.env_depth += 1;
        }
        if let Some(init) = init {
            match init {
                ForInit::VarDecl { kind, decls } => {
                    for decl in decls {
                        match kind {
                            VarKind::Var => {
                                if let Some(value) = &decl.init {
                                    self.compile_expr(value)?;
                                    self.bind_pattern(&decl.pattern, BindMode::Assign)?;
                                }
                            }
                            _ => {
                                if let Some(value) = &decl.init {
                                    self.compile_expr(value)?;
                                } else {
                                    self.emit(Op::Undefined);
                                }
                                self.bind_pattern(&decl.pattern, BindMode::Init)?;
                            }
                        }
                    }
                }
                ForInit::Expr(expr) => {
                    self.compile_expr(expr)?;
                    self.emit(Op::Pop);
                }
            }
        }
        let start = self.here();
        let test_jump = if let Some(test) = test {
            self.compile_expr(test)?;
            Some(self.emit_jump(Op::JumpIfFalse(0)))
        } else {
            None
        };
        self.targets.push(TargetCtx {
            label,
            breakable: true,
            allow_continue: true,
            breaks: Vec::new(),
            continues: Vec::new(),
            break_env: self.env_depth,
            continue_env: self.env_depth,
        });
        self.compile_stmt(body)?;
        let continue_at = self.here();
        if loop_env {
            self.emit(Op::RefreshEnv);
        }
        if let Some(update) = update {
            self.compile_expr(update)?;
            self.emit(Op::Pop);
        }
        self.emit(Op::Jump(start));
        let end = self.here();
        if let Some(jump) = test_jump {
            self.patch(jump, end);
        }
        let context = self.targets.pop().unwrap();
        for jump in context.continues {
            self.patch(jump, continue_at);
        }
        for jump in context.breaks {
            self.patch(jump, end);
        }
        if loop_env {
            self.emit(Op::PopEnv);
            self.env_depth -= 1;
        }
        Ok(())
    }

    fn compile_for_in_of(
        &mut self,
        label: Option<String>,
        left: &ForLeft,
        right: &Expr,
        body: &Stmt,
        is_of: bool,
    ) -> Result<(), String> {
        let iter_name = format!("#iter{}", self.temp_counter);
        self.temp_counter += 1;
        let index_name = format!("#idx{}", self.temp_counter);
        self.temp_counter += 1;
        self.emit(Op::PushEnv);
        self.env_depth += 1;
        self.compile_expr(right)?;
        self.emit(if is_of {
            Op::ForOfInit
        } else {
            Op::ForInKeys
        });
        let iter_index = self.chunk.string(&iter_name);
        self.emit(Op::InitVar(iter_index));
        self.emit(Op::Pop);
        let index_index = self.chunk.string(&index_name);
        if !is_of {
            self.emit_number(0.0);
            self.emit(Op::InitVar(index_index));
            self.emit(Op::Pop);
        }
        let start = self.here();
        let mut done_jumps = Vec::new();
        if !is_of {
            self.emit(Op::GetVar(index_index));
            self.emit(Op::GetVar(iter_index));
            let length_index = self.chunk.string("length");
            self.emit(Op::GetProp(length_index));
            self.emit(Op::Lt);
            done_jumps.push(self.emit_jump(Op::JumpIfFalse(0)));
        }
        self.targets.push(TargetCtx {
            label,
            breakable: true,
            allow_continue: true,
            breaks: Vec::new(),
            continues: Vec::new(),
            break_env: self.env_depth,
            continue_env: self.env_depth,
        });
        if let ForLeft::VarDecl {
            kind: VarKind::Let | VarKind::Const,
            ..
        } = left
        {
            self.emit(Op::RefreshEnv);
        }
        if is_of {
            self.emit(Op::GetVar(iter_index));
            done_jumps.push(self.emit_jump(Op::ForOfNext(0)));
            self.bind_for_left(left)?;
        } else {
            self.emit(Op::GetVar(iter_index));
            self.emit(Op::GetVar(index_index));
            self.emit(Op::GetElem);
            self.bind_for_left(left)?;
        }
        self.compile_stmt(body)?;
        let continue_at = self.here();
        if !is_of {
            self.emit(Op::GetVar(index_index));
            self.emit_number(1.0);
            self.emit(Op::Add);
            self.emit(Op::SetVar(index_index));
            self.emit(Op::Pop);
        }
        self.emit(Op::Jump(start));
        let end = self.here();
        for jump in done_jumps {
            self.patch(jump, end);
        }
        let context = self.targets.pop().unwrap();
        for jump in context.continues {
            self.patch(jump, continue_at);
        }
        for jump in context.breaks {
            self.patch(jump, end);
        }
        self.emit(Op::PopEnv);
        self.env_depth -= 1;
        Ok(())
    }

    fn bind_for_left(&mut self, left: &ForLeft) -> Result<(), String> {
        match left {
            ForLeft::VarDecl { kind, pattern } => {
                let mode = match kind {
                    VarKind::Var => BindMode::Assign,
                    _ => BindMode::Init,
                };
                self.bind_pattern(pattern, mode)
            }
            ForLeft::Pattern(pattern) => self.bind_pattern(pattern, BindMode::Assign),
        }
    }

    fn compile_switch(
        &mut self,
        label: Option<String>,
        discriminant: &Expr,
        cases: &[SwitchCase],
    ) -> Result<(), String> {
        let temp = format!("#switch{}", self.temp_counter);
        self.temp_counter += 1;
        self.emit(Op::PushEnv);
        self.env_depth += 1;
        self.compile_expr(discriminant)?;
        let temp_index = self.chunk.string(&temp);
        self.emit(Op::InitVar(temp_index));
        self.emit(Op::Pop);
        let mut case_jumps: Vec<(usize, usize)> = Vec::new();
        let mut default_index: Option<usize> = None;
        for (index, case) in cases.iter().enumerate() {
            if let Some(test) = &case.test {
                self.emit(Op::GetVar(temp_index));
                self.compile_expr(test)?;
                self.emit(Op::StrictEq);
                let jump = self.emit_jump(Op::JumpIfTrue(0));
                case_jumps.push((index, jump));
            } else {
                default_index = Some(index);
            }
        }
        let default_jump = self.emit_jump(Op::Jump(0));
        self.targets.push(TargetCtx {
            label,
            breakable: true,
            allow_continue: false,
            breaks: Vec::new(),
            continues: Vec::new(),
            break_env: self.env_depth,
            continue_env: self.env_depth,
        });
        let mut positions = Vec::with_capacity(cases.len());
        for case in cases {
            positions.push(self.here());
            for stmt in &case.body {
                self.compile_stmt(stmt)?;
            }
        }
        let end = self.here();
        for (index, jump) in case_jumps {
            self.patch(jump, positions[index]);
        }
        match default_index {
            Some(index) => self.patch(default_jump, positions[index]),
            None => self.patch(default_jump, end),
        }
        let context = self.targets.pop().unwrap();
        for jump in context.breaks {
            self.patch(jump, end);
        }
        self.emit(Op::PopEnv);
        self.env_depth -= 1;
        Ok(())
    }

    fn compile_try(
        &mut self,
        block: &[Stmt],
        catch: Option<&CatchClause>,
        finally: Option<&[Stmt]>,
    ) -> Result<(), String> {
        let begin_at = self.emit(Op::TryBegin {
            catch: NO_TARGET,
            catch_end: NO_TARGET,
            finally: NO_TARGET,
            end: 0,
        });
        self.try_depth += 1;
        self.compile_block(block)?;
        self.try_depth -= 1;
        let try_end = self.here();
        self.emit(Op::TryEnd);
        let normal_jump = self.emit_jump(Op::Jump(0));
        let mut catch_info: Option<(u32, u32, usize)> = None;
        if let Some(catch) = catch {
            let catch_pc = self.here();
            self.emit(Op::PushEnv);
            self.env_depth += 1;
            if let Some(param) = &catch.param {
                self.bind_pattern(param, BindMode::Init)?;
            } else {
                self.emit(Op::Pop);
            }
            for stmt in &catch.body {
                self.compile_stmt(stmt)?;
            }
            let catch_end = self.here();
            if finally.is_some() {
                self.emit(Op::TryEnd);
            }
            self.emit(Op::PopEnv);
            self.env_depth -= 1;
            let jump = self.emit_jump(Op::Jump(0));
            catch_info = Some((catch_pc, catch_end, jump));
        }
        let mut finally_pc = NO_TARGET;
        if let Some(finally) = finally {
            finally_pc = self.here();
            self.compile_block(finally)?;
            self.emit(Op::FinallyEnd);
        }
        let end_pc = self.here();
        let normal_target = if finally_pc != NO_TARGET {
            finally_pc
        } else {
            end_pc
        };
        self.patch(normal_jump, normal_target);
        if let Some((_, _, jump)) = catch_info {
            self.patch(jump, normal_target);
        }
        self.chunk.code[begin_at] = Op::TryBegin {
            catch: catch_info.map(|entry| entry.0).unwrap_or(NO_TARGET),
            catch_end: catch_info.map(|entry| entry.1).unwrap_or(NO_TARGET),
            finally: finally_pc,
            end: try_end,
        };
        Ok(())
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<(), String> {
        match expr {
            Expr::Number(value) => {
                self.emit_number(*value);
                Ok(())
            }
            Expr::Str(text) => {
                self.emit_str(text);
                Ok(())
            }
            Expr::Bool(true) => {
                self.emit(Op::True);
                Ok(())
            }
            Expr::Bool(false) => {
                self.emit(Op::False);
                Ok(())
            }
            Expr::Null => {
                self.emit(Op::Null);
                Ok(())
            }
            Expr::This => {
                self.emit(Op::This);
                Ok(())
            }
            Expr::Ident(name) => {
                let index = self.chunk.string(name);
                self.emit(Op::GetVar(index));
                Ok(())
            }
            Expr::Super => Err("super 只能用于成员访问或调用".to_string()),
            Expr::Template { quasis, exprs } => {
                self.emit_str(&quasis[0]);
                for (index, expr) in exprs.iter().enumerate() {
                    self.compile_expr(expr)?;
                    self.emit(Op::Add);
                    self.emit_str(&quasis[index + 1]);
                    self.emit(Op::Add);
                }
                Ok(())
            }
            Expr::Regex { pattern, flags } => {
                let pattern_index = self.chunk.string(pattern);
                let flags_index = self.chunk.string(flags);
                self.emit(Op::RegExp(pattern_index, flags_index));
                Ok(())
            }
            Expr::Array(elems) => {
                self.emit(Op::ArrayNew);
                for elem in elems {
                    match elem {
                        ArrayElem::Hole => {
                            self.emit(Op::Hole);
                            self.emit(Op::ArrayPush);
                        }
                        ArrayElem::Expr(value) => {
                            self.compile_expr(value)?;
                            self.emit(Op::ArrayPush);
                        }
                        ArrayElem::Spread(value) => {
                            self.compile_expr(value)?;
                            self.emit(Op::ArraySpread);
                        }
                    }
                }
                Ok(())
            }
            Expr::Object(props) => {
                self.emit(Op::ObjectNew);
                for prop in props {
                    match prop {
                        ObjectProp::Spread(value) => {
                            self.compile_expr(value)?;
                            self.emit(Op::ObjectSpread);
                        }
                        ObjectProp::Init { key, value } => {
                            self.compile_property_key(key)?;
                            self.compile_expr(value)?;
                            self.emit(Op::ObjectSet);
                        }
                        ObjectProp::Method { key, function } => {
                            self.compile_property_key(key)?;
                            self.compile_expr(function)?;
                            self.emit(Op::ObjectSet);
                        }
                        ObjectProp::Get { key, function } => {
                            self.compile_property_key(key)?;
                            self.compile_expr(function)?;
                            self.emit(Op::ObjectSetGetter);
                        }
                        ObjectProp::Set { key, function } => {
                            self.compile_property_key(key)?;
                            self.compile_expr(function)?;
                            self.emit(Op::ObjectSetSetter);
                        }
                    }
                }
                Ok(())
            }
            Expr::Function {
                name,
                params,
                body,
                is_async,
                is_generator,
            } => {
                let template = self.make_function(
                    name.clone().unwrap_or_default(),
                    params.clone(),
                    body,
                    false,
                    false,
                    false,
                    name.is_some(),
                    *is_async,
                    *is_generator,
                )?;
                let constant = self.chunk.constant(Constant::Func(template));
                self.emit(Op::Closure(constant));
                Ok(())
            }
            Expr::Arrow {
                params,
                body,
                is_async,
            } => {
                let template = self.make_arrow(params.clone(), body, *is_async)?;
                let constant = self.chunk.constant(Constant::Func(template));
                self.emit(Op::Closure(constant));
                Ok(())
            }
            Expr::Await(value) => {
                self.compile_expr(value)?;
                self.emit(Op::Await);
                Ok(())
            }
            Expr::Yield(value) => {
                match value {
                    Some(value) => self.compile_expr(value)?,
                    None => {
                        self.emit(Op::Undefined);
                    }
                }
                self.emit(Op::Yield);
                Ok(())
            }
            Expr::YieldStar(value) => {
                self.compile_expr(value)?;
                self.emit(Op::YieldStar);
                Ok(())
            }
            Expr::Class {
                name,
                super_class,
                methods,
            } => self.compile_class(name.as_deref(), super_class.as_deref(), methods),
            Expr::Unary { op, arg } => self.compile_unary(*op, arg),
            Expr::Update { op, prefix, arg } => self.compile_update(*op, *prefix, arg),
            Expr::Binary { op, left, right } => {
                self.compile_expr(left)?;
                self.compile_expr(right)?;
                self.emit(binary_op(*op));
                Ok(())
            }
            Expr::Logical { op, left, right } => {
                self.compile_expr(left)?;
                self.emit(Op::Dup);
                let jump = match op {
                    LogicalOp::And => self.emit_jump(Op::JumpIfFalse(0)),
                    LogicalOp::Or => self.emit_jump(Op::JumpIfTrue(0)),
                    LogicalOp::Nullish => self.emit_jump(Op::JumpIfNotNullish(0)),
                };
                self.emit(Op::Pop);
                self.compile_expr(right)?;
                let end = self.here();
                self.patch(jump, end);
                Ok(())
            }
            Expr::Assign { op, target, value } => self.compile_assign(*op, target, value),
            Expr::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.compile_expr(test)?;
                let jump_else = self.emit_jump(Op::JumpIfFalse(0));
                self.compile_expr(consequent)?;
                let jump_end = self.emit_jump(Op::Jump(0));
                let else_at = self.here();
                self.patch(jump_else, else_at);
                self.compile_expr(alternate)?;
                let end = self.here();
                self.patch(jump_end, end);
                Ok(())
            }
            Expr::Member { .. } | Expr::Call { .. } => {
                let mut jumps = Vec::new();
                self.compile_chain(expr, &mut jumps)?;
                let end = self.here();
                for jump in jumps {
                    self.patch(jump, end);
                }
                Ok(())
            }
            Expr::New { callee, args } => {
                self.compile_expr(callee)?;
                if args_have_spread(args) {
                    self.compile_args_array(args)?;
                    self.emit(Op::NewArray);
                } else {
                    let count = self.compile_arg_list(args)?;
                    self.emit(Op::New(count));
                }
                Ok(())
            }
            Expr::Sequence(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.compile_expr(item)?;
                    if index + 1 != items.len() {
                        self.emit(Op::Pop);
                    }
                }
                Ok(())
            }
        }
    }

    fn compile_property_key(&mut self, key: &PropKey) -> Result<(), String> {
        match key {
            PropKey::Name(name) => {
                self.emit_str(name);
                Ok(())
            }
            PropKey::Computed(expr) => self.compile_expr(expr),
        }
    }

    fn compile_chain(&mut self, expr: &Expr, jumps: &mut Vec<usize>) -> Result<(), String> {
        match expr {
            Expr::Member {
                object,
                property,
                optional,
            } => {
                if matches!(&**object, Expr::Super) {
                    match property {
                        MemberProp::Name(name) => {
                            let index = self.chunk.string(name);
                            self.emit(Op::GetSuperProp(index));
                        }
                        MemberProp::Computed(_) => {
                            return Err("不支持计算属性形式的 super[...]".to_string());
                        }
                    }
                    return Ok(());
                }
                self.compile_chain(object, jumps)?;
                if *optional {
                    jumps.push(self.emit(Op::OptChainJump(0)));
                }
                match property {
                    MemberProp::Name(name) => {
                        let index = self.chunk.string(name);
                        self.emit(Op::GetProp(index));
                    }
                    MemberProp::Computed(key) => {
                        self.compile_expr(key)?;
                        self.emit(Op::GetElem);
                    }
                }
                Ok(())
            }
            Expr::Call {
                callee,
                args,
                optional,
            } => {
                if matches!(&**callee, Expr::Super) {
                    if args_have_spread(args) {
                        self.compile_args_array(args)?;
                        self.emit(Op::SuperCallArray);
                    } else {
                        let count = self.compile_arg_list(args)?;
                        self.emit(Op::SuperCall(count));
                    }
                    return Ok(());
                }
                if let Expr::Member {
                    object,
                    property,
                    optional: member_optional,
                } = &**callee
                {
                    if matches!(&**object, Expr::Super) {
                        let name = match property {
                            MemberProp::Name(name) => name.clone(),
                            MemberProp::Computed(_) => {
                                return Err("不支持计算属性形式的 super[...]".to_string());
                            }
                        };
                        self.emit(Op::This);
                        let index = self.chunk.string(&name);
                        self.emit(Op::GetSuperProp(index));
                        if args_have_spread(args) {
                            self.compile_args_array(args)?;
                            self.emit(Op::CallArray);
                        } else {
                            let count = self.compile_arg_list(args)?;
                            self.emit(Op::Call(count));
                        }
                        return Ok(());
                    }
                    self.compile_chain(object, jumps)?;
                    if *member_optional {
                        jumps.push(self.emit(Op::OptChainJump(0)));
                    }
                    let spread = args_have_spread(args);
                    match property {
                        MemberProp::Name(name) => {
                            let name_index = self.chunk.string(name);
                            if *optional {
                                self.emit(Op::Dup);
                                self.emit(Op::GetProp(name_index));
                                jumps.push(self.emit(Op::OptCallJump(0)));
                                if spread {
                                    self.compile_args_array(args)?;
                                    self.emit(Op::CallArray);
                                } else {
                                    let count = self.compile_arg_list(args)?;
                                    self.emit(Op::Call(count));
                                }
                            } else if spread {
                                self.compile_args_array(args)?;
                                self.emit(Op::CallMethodArray(name_index));
                            } else {
                                let count = self.compile_arg_list(args)?;
                                self.emit(Op::CallMethod(name_index, count));
                            }
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(key)?;
                            if spread {
                                self.compile_args_array(args)?;
                                self.emit(Op::CallElemArray);
                            } else {
                                let count = self.compile_arg_list(args)?;
                                self.emit(Op::CallElem(count));
                            }
                        }
                    }
                    return Ok(());
                }
                self.emit(Op::Undefined);
                self.compile_chain(callee, jumps)?;
                if *optional {
                    jumps.push(self.emit(Op::OptCallJump(0)));
                }
                if args_have_spread(args) {
                    self.compile_args_array(args)?;
                    self.emit(Op::CallArray);
                } else {
                    let count = self.compile_arg_list(args)?;
                    self.emit(Op::Call(count));
                }
                Ok(())
            }
            other => self.compile_expr(other),
        }
    }

    fn compile_arg_list(&mut self, args: &[CallArg]) -> Result<u32, String> {
        let mut count = 0;
        for arg in args {
            match arg {
                CallArg::Expr(value) => self.compile_expr(value)?,
                CallArg::Spread(value) => {
                    // Only called when no spread exists, but stay total.
                    self.compile_expr(value)?;
                }
            }
            count += 1;
        }
        Ok(count)
    }

    fn compile_args_array(&mut self, args: &[CallArg]) -> Result<(), String> {
        self.emit(Op::ArrayNew);
        for arg in args {
            match arg {
                CallArg::Expr(value) => {
                    self.compile_expr(value)?;
                    self.emit(Op::ArrayPush);
                }
                CallArg::Spread(value) => {
                    self.compile_expr(value)?;
                    self.emit(Op::ArraySpread);
                }
            }
        }
        Ok(())
    }

    fn compile_unary(&mut self, op: UnaryOp, arg: &Expr) -> Result<(), String> {
        match op {
            UnaryOp::TypeOf => {
                if let Expr::Ident(name) = arg {
                    let index = self.chunk.string(name);
                    self.emit(Op::TypeOfVar(index));
                } else {
                    self.compile_expr(arg)?;
                    self.emit(Op::TypeOf);
                }
                Ok(())
            }
            UnaryOp::Void => {
                self.compile_expr(arg)?;
                self.emit(Op::Pop);
                self.emit(Op::Undefined);
                Ok(())
            }
            UnaryOp::Delete => {
                match arg {
                    Expr::Ident(name) => {
                        let index = self.chunk.string(name);
                        self.emit(Op::DeleteVar(index));
                    }
                    Expr::Member {
                        object, property, ..
                    } => {
                        self.compile_expr(object)?;
                        match property {
                            MemberProp::Name(name) => {
                                let index = self.chunk.string(name);
                                self.emit(Op::DeleteProp(index));
                            }
                            MemberProp::Computed(key) => {
                                self.compile_expr(key)?;
                                self.emit(Op::DeleteElem);
                            }
                        }
                    }
                    other => {
                        self.compile_expr(other)?;
                        self.emit(Op::Pop);
                        self.emit(Op::True);
                    }
                }
                Ok(())
            }
            UnaryOp::Neg => {
                self.compile_expr(arg)?;
                self.emit(Op::Neg);
                Ok(())
            }
            UnaryOp::Pos => {
                self.compile_expr(arg)?;
                self.emit(Op::Pos);
                Ok(())
            }
            UnaryOp::Not => {
                self.compile_expr(arg)?;
                self.emit(Op::Not);
                Ok(())
            }
            UnaryOp::BitNot => {
                self.compile_expr(arg)?;
                self.emit(Op::BitNot);
                Ok(())
            }
        }
    }

    fn compile_update(&mut self, op: UpdateOp, prefix: bool, arg: &Expr) -> Result<(), String> {
        let delta = if op == UpdateOp::Inc { 1i8 } else { -1i8 };
        match arg {
            Expr::Ident(name) => {
                let index = self.chunk.string(name);
                if prefix {
                    self.emit(Op::GetVar(index));
                    self.emit_number(1.0);
                    self.emit(if delta > 0 { Op::Add } else { Op::Sub });
                    self.emit(Op::SetVar(index));
                } else {
                    self.emit(Op::GetVar(index));
                    self.emit(Op::Dup);
                    self.emit_number(1.0);
                    self.emit(if delta > 0 { Op::Add } else { Op::Sub });
                    self.emit(Op::SetVar(index));
                    self.emit(Op::Pop);
                }
                Ok(())
            }
            Expr::Member {
                object, property, ..
            } => {
                self.compile_expr(object)?;
                match property {
                    MemberProp::Name(name) => {
                        let index = self.chunk.string(name);
                        self.emit(Op::UpdateProp(index, delta, prefix));
                    }
                    MemberProp::Computed(key) => {
                        self.compile_expr(key)?;
                        self.emit(Op::UpdateElem(delta, prefix));
                    }
                }
                Ok(())
            }
            _ => Err("自增/自减的目标无效".to_string()),
        }
    }

    fn compile_assign(
        &mut self,
        op: AssignOp,
        target: &Expr,
        value: &Expr,
    ) -> Result<(), String> {
        match target {
            Expr::Ident(name) => {
                let index = self.chunk.string(name);
                match op {
                    AssignOp::Assign => {
                        self.compile_expr(value)?;
                        self.emit(Op::SetVar(index));
                    }
                    AssignOp::And | AssignOp::Or | AssignOp::Nullish => {
                        self.emit(Op::GetVar(index));
                        self.emit(Op::Dup);
                        let jump = match op {
                            AssignOp::And => self.emit_jump(Op::JumpIfFalse(0)),
                            AssignOp::Or => self.emit_jump(Op::JumpIfTrue(0)),
                            _ => self.emit_jump(Op::JumpIfNotNullish(0)),
                        };
                        self.emit(Op::Pop);
                        self.compile_expr(value)?;
                        self.emit(Op::SetVar(index));
                        let end = self.here();
                        self.patch(jump, end);
                    }
                    other => {
                        self.emit(Op::GetVar(index));
                        self.compile_expr(value)?;
                        self.emit(assign_binary_op(other)?);
                        self.emit(Op::SetVar(index));
                    }
                }
                Ok(())
            }
            Expr::Member {
                object, property, ..
            } => match property {
                MemberProp::Name(name) => {
                    let index = self.chunk.string(name);
                    match op {
                        AssignOp::Assign => {
                            self.compile_expr(object)?;
                            self.compile_expr(value)?;
                            self.emit(Op::SetProp(index));
                        }
                        AssignOp::And | AssignOp::Or | AssignOp::Nullish => {
                            self.compile_expr(object)?;
                            self.emit(Op::Dup);
                            self.emit(Op::GetProp(index));
                            self.emit(Op::Dup);
                            let keep = match op {
                                AssignOp::And => self.emit_jump(Op::JumpIfFalse(0)),
                                AssignOp::Or => self.emit_jump(Op::JumpIfTrue(0)),
                                _ => self.emit_jump(Op::JumpIfNotNullish(0)),
                            };
                            self.emit(Op::Pop);
                            self.compile_expr(value)?;
                            self.emit(Op::SetProp(index));
                            let done = self.emit_jump(Op::Jump(0));
                            let keep_at = self.here();
                            self.patch(keep, keep_at);
                            self.emit(Op::Nip);
                            let end = self.here();
                            self.patch(done, end);
                        }
                        other => {
                            self.compile_expr(object)?;
                            self.emit(Op::Dup);
                            self.emit(Op::GetProp(index));
                            self.compile_expr(value)?;
                            self.emit(assign_binary_op(other)?);
                            self.emit(Op::SetProp(index));
                        }
                    }
                    Ok(())
                }
                MemberProp::Computed(key) => match op {
                    AssignOp::Assign => {
                        self.compile_expr(object)?;
                        self.compile_expr(key)?;
                        self.compile_expr(value)?;
                        self.emit(Op::SetElem);
                        Ok(())
                    }
                    AssignOp::And | AssignOp::Or | AssignOp::Nullish => {
                        Err("暂不支持计算属性上的逻辑赋值".to_string())
                    }
                    other => {
                        self.compile_expr(object)?;
                        self.compile_expr(key)?;
                        self.emit(Op::Dup2);
                        self.emit(Op::GetElem);
                        self.compile_expr(value)?;
                        self.emit(assign_binary_op(other)?);
                        self.emit(Op::SetElem);
                        Ok(())
                    }
                },
            },
            Expr::Array(_) | Expr::Object(_) => {
                let pattern = expr_to_pattern(target)?;
                self.compile_expr(value)?;
                self.bind_pattern(&pattern, BindMode::Assign)
            }
            _ => Err("赋值目标无效".to_string()),
        }
    }

    fn bind_pattern(&mut self, pattern: &Pattern, mode: BindMode) -> Result<(), String> {
        match pattern {
            Pattern::Name(name) => {
                let index = self.chunk.string(name);
                self.emit(match mode {
                    BindMode::Init => Op::InitVar(index),
                    BindMode::Assign => Op::SetVar(index),
                });
                self.emit(Op::Pop);
                Ok(())
            }
            Pattern::Array(elems) => {
                for (position, elem) in elems.iter().enumerate() {
                    if elem.rest {
                        if let Some(target) = &elem.target {
                            self.emit(Op::Dup);
                            self.emit(Op::SliceFrom(position as u32));
                            self.bind_pattern(target, mode)?;
                        }
                        continue;
                    }
                    let Some(target) = &elem.target else {
                        continue;
                    };
                    self.emit(Op::Dup);
                    self.emit_number(position as f64);
                    self.emit(Op::GetElem);
                    if let Some(default) = &elem.default {
                        self.emit(Op::Dup);
                        let jump = self.emit_jump(Op::JumpIfNotUndefined(0));
                        self.emit(Op::Pop);
                        self.compile_expr(default)?;
                        let done = self.here();
                        self.patch(jump, done);
                    }
                    self.bind_pattern(target, mode)?;
                }
                self.emit(Op::Pop);
                Ok(())
            }
            Pattern::Object(props) => {
                let mut keys: Vec<String> = props
                    .iter()
                    .filter(|prop| !prop.rest)
                    .map(|prop| prop.key.clone())
                    .collect();
                for prop in props {
                    if prop.rest {
                        self.emit(Op::Dup);
                        let joined = keys.join("\u{1}");
                        let index = self.chunk.string(&joined);
                        self.emit(Op::ObjectRest(index));
                        self.bind_pattern(&prop.value, mode)?;
                    } else {
                        self.emit(Op::Dup);
                        let index = self.chunk.string(&prop.key);
                        self.emit(Op::GetProp(index));
                        if let Some(default) = &prop.default {
                            self.emit(Op::Dup);
                            let jump = self.emit_jump(Op::JumpIfNotUndefined(0));
                            self.emit(Op::Pop);
                            self.compile_expr(default)?;
                            let done = self.here();
                            self.patch(jump, done);
                        }
                        self.bind_pattern(&prop.value, mode)?;
                    }
                }
                keys.clear();
                self.emit(Op::Pop);
                Ok(())
            }
        }
    }

    fn compile_params(&mut self, params: &[Param]) -> Result<(), String> {
        for (position, param) in params.iter().enumerate() {
            if param.rest {
                self.emit(Op::RestArgs(position as u32));
                self.bind_pattern(&param.pattern, BindMode::Init)?;
                continue;
            }
            match &param.pattern {
                Pattern::Name(name) => {
                    if let Some(default) = &param.default {
                        let index = self.chunk.string(name);
                        self.emit(Op::GetVar(index));
                        self.emit(Op::Dup);
                        let defined = self.emit_jump(Op::JumpIfNotUndefined(0));
                        self.emit(Op::Pop);
                        self.compile_expr(default)?;
                        self.emit(Op::SetVar(index));
                        self.emit(Op::Pop);
                        let done = self.emit_jump(Op::Jump(0));
                        let at = self.here();
                        self.patch(defined, at);
                        self.emit(Op::Pop);
                        let end = self.here();
                        self.patch(done, end);
                    }
                }
                _ => {
                    self.emit(Op::ArgAt(position as u32));
                    if let Some(default) = &param.default {
                        self.emit(Op::Dup);
                        let jump = self.emit_jump(Op::JumpIfNotUndefined(0));
                        self.emit(Op::Pop);
                        self.compile_expr(default)?;
                        let done = self.here();
                        self.patch(jump, done);
                    }
                    self.bind_pattern(&param.pattern, BindMode::Init)?;
                }
            }
        }
        Ok(())
    }

    fn make_function(
        &mut self,
        name: String,
        params: Vec<Param>,
        body: &[Stmt],
        is_arrow: bool,
        is_class: bool,
        is_derived: bool,
        bind_name: bool,
        is_async: bool,
        is_generator: bool,
    ) -> Result<Rc<FuncTemplate>, String> {
        let arity = params
            .iter()
            .take_while(|param| param.default.is_none() && !param.rest)
            .count() as u32;
        let mut compiler = Compiler::new(false);
        compiler.compile_params(&params)?;
        compiler.hoist(body)?;
        for stmt in body {
            compiler.compile_stmt(stmt)?;
        }
        compiler.emit(Op::Undefined);
        compiler.emit(Op::Return);
        Ok(Rc::new(FuncTemplate {
            name,
            params,
            chunk: Rc::new(compiler.chunk),
            is_arrow,
            is_class,
            is_derived,
            is_async,
            is_generator,
            bind_name,
            arity,
        }))
    }

    fn make_arrow(
        &mut self,
        params: Vec<Param>,
        body: &ArrowBody,
        is_async: bool,
    ) -> Result<Rc<FuncTemplate>, String> {
        let arity = params
            .iter()
            .take_while(|param| param.default.is_none() && !param.rest)
            .count() as u32;
        let mut compiler = Compiler::new(false);
        compiler.compile_params(&params)?;
        match body {
            ArrowBody::Expr(expr) => {
                compiler.compile_expr(expr)?;
                compiler.emit(Op::Return);
            }
            ArrowBody::Block(statements) => {
                compiler.hoist(statements)?;
                for stmt in statements {
                    compiler.compile_stmt(stmt)?;
                }
                compiler.emit(Op::Undefined);
                compiler.emit(Op::Return);
            }
        }
        Ok(Rc::new(FuncTemplate {
            name: String::new(),
            params,
            chunk: Rc::new(compiler.chunk),
            is_arrow: true,
            is_class: false,
            is_derived: false,
            is_async,
            is_generator: false,
            bind_name: false,
            arity,
        }))
    }

    fn compile_class(
        &mut self,
        name: Option<&str>,
        super_class: Option<&Expr>,
        methods: &[MethodDef],
    ) -> Result<(), String> {
        if let Some(super_expr) = super_class {
            self.compile_expr(super_expr)?;
        } else {
            self.emit(Op::Undefined);
        }
        let constructor = methods
            .iter()
            .find(|method| method.kind == MethodKind::Constructor && !method.is_static);
        let template = match constructor {
            Some(method) => self.make_function(
                name.unwrap_or("").to_string(),
                method.params.clone(),
                &method.body,
                false,
                true,
                super_class.is_some(),
                false,
                false,
                false,
            )?,
            None if super_class.is_some() => {
                // Default derived constructor: `super(...arguments)`.
                let mut chunk = Chunk::new(false);
                chunk.emit(Op::RestArgs(0), 0);
                chunk.emit(Op::SuperCallArray, 0);
                chunk.emit(Op::Pop, 0);
                chunk.emit(Op::Undefined, 0);
                chunk.emit(Op::Return, 0);
                Rc::new(FuncTemplate {
                    name: name.unwrap_or("").to_string(),
                    params: Vec::new(),
                    chunk: Rc::new(chunk),
                    is_arrow: false,
                    is_class: true,
                    is_derived: true,
                    is_async: false,
                    is_generator: false,
                    bind_name: false,
                    arity: 0,
                })
            }
            None => self.make_function(
                name.unwrap_or("").to_string(),
                Vec::new(),
                &[],
                false,
                true,
                false,
                false,
                false,
                false,
            )?,
        };
        let constant = self.chunk.constant(Constant::Func(template));
        self.emit(Op::ClassCreate(constant));
        for method in methods {
            if method.kind == MethodKind::Constructor && !method.is_static {
                continue;
            }
            let method_name = match &method.key {
                PropKey::Name(name) => name.clone(),
                PropKey::Computed(_) => String::new(),
            };
            let template = self.make_function(
                method_name,
                method.params.clone(),
                &method.body,
                false,
                false,
                false,
                false,
                method.is_async,
                method.is_generator,
            )?;
            let constant = self.chunk.constant(Constant::Func(template));
            if method.is_static {
                self.compile_property_key(&method.key)?;
                self.emit(Op::Closure(constant));
                match method.kind {
                    MethodKind::Get => self.emit(Op::DefineGetter),
                    MethodKind::Set => self.emit(Op::DefineSetter),
                    _ => self.emit(Op::DefineMethod),
                };
            } else {
                self.emit(Op::Dup);
                let proto = self.chunk.string("prototype");
                self.emit(Op::GetProp(proto));
                self.compile_property_key(&method.key)?;
                self.emit(Op::Closure(constant));
                match method.kind {
                    MethodKind::Get => self.emit(Op::DefineGetter),
                    MethodKind::Set => self.emit(Op::DefineSetter),
                    _ => self.emit(Op::DefineMethod),
                };
                self.emit(Op::Pop);
            }
        }
        Ok(())
    }
}

fn args_have_spread(args: &[CallArg]) -> bool {
    args.iter().any(|arg| matches!(arg, CallArg::Spread(_)))
}

fn binary_op(op: BinOp) -> Op {
    match op {
        BinOp::Add => Op::Add,
        BinOp::Sub => Op::Sub,
        BinOp::Mul => Op::Mul,
        BinOp::Div => Op::Div,
        BinOp::Mod => Op::Mod,
        BinOp::Pow => Op::Pow,
        BinOp::Eq => Op::Eq,
        BinOp::Neq => Op::Neq,
        BinOp::StrictEq => Op::StrictEq,
        BinOp::StrictNeq => Op::StrictNeq,
        BinOp::Lt => Op::Lt,
        BinOp::Gt => Op::Gt,
        BinOp::Le => Op::Le,
        BinOp::Ge => Op::Ge,
        BinOp::BitAnd => Op::BitAnd,
        BinOp::BitOr => Op::BitOr,
        BinOp::BitXor => Op::BitXor,
        BinOp::Shl => Op::Shl,
        BinOp::Shr => Op::Shr,
        BinOp::UShr => Op::UShr,
        BinOp::In => Op::In,
        BinOp::InstanceOf => Op::InstanceOf,
    }
}

fn assign_binary_op(op: AssignOp) -> Result<Op, String> {
    match op {
        AssignOp::Add => Ok(Op::Add),
        AssignOp::Sub => Ok(Op::Sub),
        AssignOp::Mul => Ok(Op::Mul),
        AssignOp::Div => Ok(Op::Div),
        AssignOp::Mod => Ok(Op::Mod),
        AssignOp::Pow => Ok(Op::Pow),
        AssignOp::Shl => Ok(Op::Shl),
        AssignOp::Shr => Ok(Op::Shr),
        AssignOp::UShr => Ok(Op::UShr),
        AssignOp::BitAnd => Ok(Op::BitAnd),
        AssignOp::BitOr => Ok(Op::BitOr),
        AssignOp::BitXor => Ok(Op::BitXor),
        _ => Err("无效的复合赋值运算符".to_string()),
    }
}

fn collect_hoisted<'a>(
    body: &'a [Stmt],
    vars: &mut Vec<String>,
    functions: &mut Vec<&'a FunctionDecl>,
) {
    for stmt in body {
        collect_stmt_hoisted(stmt, vars, functions);
    }
}

fn collect_stmt_hoisted<'a>(
    stmt: &'a Stmt,
    vars: &mut Vec<String>,
    functions: &mut Vec<&'a FunctionDecl>,
) {
    match stmt {
        Stmt::VarDecl {
            kind: VarKind::Var,
            decls,
        } => {
            for decl in decls {
                crate::value::pattern_names(&decl.pattern, vars);
            }
        }
        Stmt::FunctionDecl(function) => functions.push(function),
        Stmt::Block(items) => collect_hoisted(items, vars, functions),
        Stmt::If {
            consequent,
            alternate,
            ..
        } => {
            collect_stmt_hoisted(consequent, vars, functions);
            if let Some(alternate) = alternate {
                collect_stmt_hoisted(alternate, vars, functions);
            }
        }
        Stmt::While { body, .. }
        | Stmt::DoWhile { body, .. }
        | Stmt::Labeled { body, .. } => collect_stmt_hoisted(body, vars, functions),
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::VarDecl {
                kind: VarKind::Var,
                decls,
            }) = init
            {
                for decl in decls {
                    crate::value::pattern_names(&decl.pattern, vars);
                }
            }
            collect_stmt_hoisted(body, vars, functions);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            if let ForLeft::VarDecl {
                kind: VarKind::Var,
                pattern,
            } = left
            {
                crate::value::pattern_names(pattern, vars);
            }
            collect_stmt_hoisted(body, vars, functions);
        }
        Stmt::Switch { cases, .. } => {
            for case in cases {
                collect_hoisted(&case.body, vars, functions);
            }
        }
        Stmt::Try {
            block,
            catch,
            finally,
        } => {
            collect_hoisted(block, vars, functions);
            if let Some(catch) = catch {
                collect_hoisted(&catch.body, vars, functions);
            }
            if let Some(finally) = finally {
                collect_hoisted(finally, vars, functions);
            }
        }
        _ => {}
    }
}

fn expr_to_pattern(expr: &Expr) -> Result<Pattern, String> {
    match expr {
        Expr::Ident(name) => Ok(Pattern::Name(name.clone())),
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
                        target: Some(expr_to_pattern(inner)?),
                        default: None,
                        rest: true,
                    }),
                    ArrayElem::Expr(inner) => {
                        let (target, default) = match inner {
                            Expr::Assign {
                                op: AssignOp::Assign,
                                target,
                                value,
                            } => (&**target, Some((&**value).clone())),
                            other => (other, None),
                        };
                        out.push(ArrayPatternElem {
                            target: Some(expr_to_pattern(target)?),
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
                        value: expr_to_pattern(inner)?,
                        default: None,
                        rest: true,
                    }),
                    ObjectProp::Init { key, value } => {
                        let key_name = match key {
                            PropKey::Name(name) => name.clone(),
                            PropKey::Computed(Expr::Str(text)) => text.clone(),
                            PropKey::Computed(Expr::Number(number)) => {
                                crate::numfmt::number_to_string(*number)
                            }
                            PropKey::Computed(_) => {
                                return Err("解构赋值不支持非常量计算键".to_string());
                            }
                        };
                        let (target, default) = match value {
                            Expr::Assign {
                                op: AssignOp::Assign,
                                target,
                                value,
                            } => (&**target, Some((&**value).clone())),
                            other => (other, None),
                        };
                        out.push(ObjectPatternProp {
                            key: key_name,
                            computed: false,
                            value: expr_to_pattern(target)?,
                            default,
                            rest: false,
                        });
                    }
                    _ => return Err("解构赋值目标只能是属性".to_string()),
                }
            }
            Ok(Pattern::Object(out))
        }
        _ => Err("无效的解构赋值目标".to_string()),
    }
}
