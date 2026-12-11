//! Yaoyan compiler: syntax tree to linked bytecode.
//!
//! Modules are compiled depth first and linked into one [`Program`]. Function
//! names are qualified as `module 之 name`; `取 「路径」 之 书 为 别名 。`
//! resolves an alias to another module's export table. Each module's top-level
//! statements become a function guarded by a global flag, so importing the same
//! module from several places runs its initialisation once.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use crate::bytecode::{self, Function, Program};
use crate::parser::{BinOp, Callee, Expr, Item, Stmt, UnOp, parse};

/// Maximum nesting of `取 … 之 书 为 …` imports.
const MAX_MODULE_DEPTH: usize = 8;

/// A compile-time diagnostic with source position when one is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    /// One-based source line, or zero when the error has no position.
    pub line: usize,
    /// One-based source column.
    pub column: usize,
    /// Human-readable description.
    pub message: String,
}

impl CompileError {
    pub fn at(line: usize, column: usize, message: String) -> Self {
        Self {
            line,
            column,
            message,
        }
    }

    fn plain(message: String) -> Self {
        Self::at(0, 0, message)
    }

    fn in_module(mut self, path: &str) -> Self {
        self.message = format!("{path}: {}", self.message);
        self
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            formatter.write_str(&self.message)
        } else {
            write!(formatter, "{}:{}: {}", self.line, self.column, self.message)
        }
    }
}

impl core::error::Error for CompileError {}

/// Supplies module source text for `取 … 之 书 为 …`.
pub trait Loader {
    /// Returns the source for a module path exactly as written in the program.
    fn load(&mut self, path: &str) -> Result<String, String>;
}

/// In-memory [`Loader`] used by tests and the REPL.
#[derive(Default)]
pub struct MapLoader {
    files: BTreeMap<String, String>,
}

impl MapLoader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one module source under a path.
    pub fn insert(&mut self, path: &str, source: &str) {
        self.files.insert(path.to_string(), source.to_string());
    }
}

impl Loader for MapLoader {
    fn load(&mut self, path: &str) -> Result<String, String> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| format!("`{path}` 这本书没有登记"))
    }
}

#[derive(Clone, Copy, Debug)]
enum Export {
    Function(u32),
    Value(u32),
}

#[derive(Clone, Debug)]
struct ModuleInfo {
    exports: BTreeMap<String, Export>,
    main: u32,
    /// Record declarations this module handed to other files.
    records: BTreeMap<String, Vec<String>>,
}

struct ModuleContext {
    imports: BTreeMap<String, ModuleInfo>,
    functions: BTreeMap<String, (u32, usize)>,
    globals: BTreeMap<String, u32>,
    records: BTreeMap<String, Vec<String>>,
}

struct FunctionContext {
    locals: Vec<(String, u32)>,
    slots: u32,
    module_level: bool,
}

struct Compiler<'a> {
    loader: &'a mut dyn Loader,
    functions: Vec<Function>,
    code: Vec<u8>,
    constants: Vec<String>,
    globals: usize,
    modules: BTreeMap<String, ModuleInfo>,
    loading: Vec<String>,
}

/// Compiles `source` as the module at `path` and links its imports.
pub fn compile(path: &str, source: &str, loader: &mut dyn Loader) -> Result<Program, CompileError> {
    let mut compiler = Compiler {
        loader,
        functions: Vec::new(),
        code: Vec::new(),
        constants: Vec::new(),
        globals: 0,
        modules: BTreeMap::new(),
        loading: Vec::new(),
    };
    let root = compiler.compile_module(path, source)?;
    Ok(Program {
        functions: compiler.functions,
        code: compiler.code,
        constants: compiler.constants,
        globals: compiler.globals,
        entry: root.main,
    })
}

/// Compiles a self-contained snippet; `取 … 之 书 为 …` paths are still
/// resolved by the supplied loader.
pub fn compile_source(source: &str, loader: &mut dyn Loader) -> Result<Program, CompileError> {
    compile("内存", source, loader)
}

impl Compiler<'_> {
    fn compile_module(&mut self, path: &str, source: &str) -> Result<ModuleInfo, CompileError> {
        if let Some(info) = self.modules.get(path) {
            return Ok(info.clone());
        }
        if self.loading.iter().any(|active| active == path) {
            return Err(CompileError::plain(format!(
                "模块导入出现循环：`{path}`"
            )));
        }
        if self.loading.len() >= MAX_MODULE_DEPTH {
            return Err(CompileError::plain(format!(
                "模块导入深度超过 {MAX_MODULE_DEPTH}：`{path}`"
            )));
        }
        self.loading.push(path.to_string());

        let ast = parse(source).map_err(|error| error.in_module(path))?;
        let mut records: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut shared_records: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for item in &ast.items {
            let Item::Record {
                name,
                fields,
                shared,
            } = item
            else {
                continue;
            };
            if records.contains_key(name) {
                return Err(CompileError::plain(format!(
                    "{path}: 物 `{name}` 重复声明"
                )));
            }
            for (index, field) in fields.iter().enumerate() {
                if fields[..index].contains(field) {
                    return Err(CompileError::plain(format!(
                        "{path}: 物 `{name}` 的字段 `{field}` 重复"
                    )));
                }
            }
            records.insert(name.clone(), fields.clone());
            if *shared {
                shared_records.insert(name.clone(), fields.clone());
            }
        }
        let mut context = ModuleContext {
            imports: BTreeMap::new(),
            functions: BTreeMap::new(),
            globals: BTreeMap::new(),
            records,
        };
        let mut exports = BTreeMap::new();

        for item in &ast.items {
            let Item::Import {
                path: target,
                alias,
            } = item
            else {
                continue;
            };
            if context.imports.contains_key(alias) {
                return Err(CompileError::plain(format!(
                    "{path}: 导入别名 `{alias}` 重复声明"
                )));
            }
            let dependency_source = self.loader.load(target).map_err(|message| {
                CompileError::plain(format!("{path}: 无法加载 `{target}`：{message}"))
            })?;
            let dependency = self.compile_module(target, &dependency_source)?;
            context.imports.insert(alias.clone(), dependency);
        }

        let guard = self.allocate_global();
        let main_index = self.reserve_function(format!("{path} 之 始"));

        for item in &ast.items {
            match item {
                Item::Value {
                    name,
                    shared,
                    value: _,
                } => {
                    if name_taken(&context, name) || context.records.contains_key(name) {
                        return Err(CompileError::plain(format!(
                            "{path}: `{name}` 重复声明"
                        )));
                    }
                    let slot = self.allocate_global();
                    if *shared {
                        exports.insert(name.clone(), Export::Value(slot));
                    }
                    context.globals.insert(name.clone(), slot);
                }
                Item::Task {
                    name,
                    params,
                    shared,
                    body: _,
                } => {
                    if name_taken(&context, name) || context.records.contains_key(name) {
                        return Err(CompileError::plain(format!(
                            "{path}: `{name}` 重复声明"
                        )));
                    }
                    let index = self.reserve_function(format!("{path} 之 {name}"));
                    if *shared {
                        exports.insert(name.clone(), Export::Function(index));
                    }
                    context
                        .functions
                        .insert(name.clone(), (index, params.len()));
                }
                _ => {}
            }
        }

        // Reserve module globals not covered by direct declarations.
        self.modules.insert(
            path.to_string(),
            ModuleInfo {
                exports: exports.clone(),
                main: main_index,
                records: shared_records,
            },
        );

        let start = self.code.len() as u32;
        self.emit(bytecode::LOAD_GLOBAL);
        self.u32(guard);
        let skip = self.emit_jump(bytecode::JUMP_IF_FALSE);
        self.emit(bytecode::PUSH_UNIT);
        self.emit(bytecode::RETURN);
        let initialise = self.code.len() as u32;
        self.patch(skip, initialise);
        self.emit(bytecode::PUSH_INT);
        self.i64(1);
        self.emit(bytecode::STORE_GLOBAL);
        self.u32(guard);

        let mut frame = FunctionContext {
            locals: Vec::new(),
            slots: 0,
            module_level: true,
        };
        for item in &ast.items {
            match item {
                Item::Import { alias, .. } => {
                    let dependency = context
                        .imports
                        .get(alias)
                        .expect("import registered before compiling");
                    self.emit(bytecode::CALL);
                    self.u32(dependency.main);
                    self.emit(bytecode::POP);
                }
                Item::Value { name, value, .. } => {
                    self.compile_expr(&context, &frame, value)?;
                    let slot = *context
                        .globals
                        .get(name)
                        .expect("declared globals are pre-scanned");
                    self.emit(bytecode::STORE_GLOBAL);
                    self.u32(slot);
                }
                Item::Task { .. } => {}
                Item::Record { .. } => {}
                Item::Stmt(stmt) => self.compile_stmt(&mut context, &mut frame, stmt)?,
            }
        }
        self.emit(bytecode::PUSH_UNIT);
        self.emit(bytecode::RETURN);
        self.functions[main_index as usize].entry = start;
        // Module-level `试` blocks still need local slots for their caught name.
        self.functions[main_index as usize].slots = frame.slots;

        for item in &ast.items {
            let Item::Task {
                name, params, body, ..
            } = item
            else {
                continue;
            };
            let index = context
                .functions
                .get(name)
                .expect("tasks are pre-scanned")
                .0;
            let start = self.code.len() as u32;
            let mut frame = FunctionContext {
                locals: params
                    .iter()
                    .enumerate()
                    .map(|(slot, name)| (name.clone(), slot as u32))
                    .collect(),
                slots: params.len() as u32,
                module_level: false,
            };
            for statement in body {
                self.compile_stmt(&mut context, &mut frame, statement)?;
            }
            if self.code.last() != Some(&bytecode::RETURN) {
                self.emit(bytecode::PUSH_UNIT);
                self.emit(bytecode::RETURN);
            }
            self.functions[index as usize].entry = start;
            self.functions[index as usize].params = params.len() as u32;
            self.functions[index as usize].slots = frame.slots;
        }

        self.loading.pop();
        let info = self
            .modules
            .get(path)
            .cloned()
            .expect("module recorded after compilation");
        Ok(info)
    }

    fn compile_stmt(
        &mut self,
        context: &mut ModuleContext,
        frame: &mut FunctionContext,
        statement: &Stmt,
    ) -> Result<(), CompileError> {
        match statement {
            Stmt::Value { name, value } => {
                if frame.module_level {
                    if name_taken(context, name) {
                        return Err(CompileError::plain(format!("`{name}` 重复声明")));
                    }
                    let slot = self.allocate_global();
                    context.globals.insert(name.clone(), slot);
                    self.compile_expr(context, frame, value)?;
                    self.emit(bytecode::STORE_GLOBAL);
                    self.u32(slot);
                } else {
                    if frame.locals.iter().any(|(local, _)| local == name) {
                        return Err(CompileError::plain(format!(
                            "做法内 `{name}` 重复声明"
                        )));
                    }
                    self.compile_expr(context, frame, value)?;
                    let slot = frame.slots;
                    frame.slots += 1;
                    frame.locals.push((name.clone(), slot));
                    self.emit(bytecode::STORE);
                    self.u32(slot);
                }
            }
            Stmt::Assign { name, value } => {
                let local = frame
                    .locals
                    .iter()
                    .rev()
                    .find(|(local, _)| local == name)
                    .map(|(_, slot)| *slot);
                let global = context.globals.get(name).copied();
                match (local, global) {
                    (Some(slot), _) => {
                        self.compile_expr(context, frame, value)?;
                        self.emit(bytecode::STORE);
                        self.u32(slot);
                    }
                    (None, Some(slot)) => {
                        self.compile_expr(context, frame, value)?;
                        self.emit(bytecode::STORE_GLOBAL);
                        self.u32(slot);
                    }
                    _ => {
                        return Err(CompileError::plain(format!(
                            "不能给未定义的名字 `{name}` 赋值"
                        )));
                    }
                }
            }
            Stmt::AssignField {
                base,
                field,
                value,
            } => {
                self.compile_load(context, frame, base)?;
                self.compile_expr(context, frame, value)?;
                let index = self.constant(field);
                self.emit(bytecode::FIELD_SET);
                self.u32(index);
            }
            Stmt::Say(expr) => {
                self.compile_expr(context, frame, expr)?;
                self.emit(bytecode::SAY);
                self.emit(bytecode::POP);
            }
            Stmt::Expr(expr) => {
                self.compile_expr(context, frame, expr)?;
                self.emit(bytecode::POP);
            }
            Stmt::Give(expr) => {
                self.compile_expr(context, frame, expr)?;
                self.emit(bytecode::RETURN);
            }
            Stmt::When {
                cond,
                then_body,
                else_body,
            } => {
                self.compile_expr(context, frame, cond)?;
                let to_else = self.emit_jump(bytecode::JUMP_IF_FALSE);
                for statement in then_body {
                    self.compile_stmt(context, frame, statement)?;
                }
                if else_body.is_empty() {
                    let end = self.code.len() as u32;
                    self.patch(to_else, end);
                } else {
                    let to_end = self.emit_jump(bytecode::JUMP);
                    let start = self.code.len() as u32;
                    self.patch(to_else, start);
                    for statement in else_body {
                        self.compile_stmt(context, frame, statement)?;
                    }
                    let end = self.code.len() as u32;
                    self.patch(to_end, end);
                }
            }
            Stmt::LoopWhile { cond, body } => {
                let start = self.code.len() as u32;
                self.compile_expr(context, frame, cond)?;
                let exit = self.emit_jump(bytecode::JUMP_IF_FALSE);
                for statement in body {
                    self.compile_stmt(context, frame, statement)?;
                }
                self.emit(bytecode::JUMP);
                self.u32(start);
                let end = self.code.len() as u32;
                self.patch(exit, end);
            }
            Stmt::Attempt {
                body,
                catch_name,
                catch_body,
            } => {
                // The caught name lives in its own slot, so the body may use it
                // only after the failure and the handler can fill it in.
                if frame.locals.iter().any(|(local, _)| local == catch_name) {
                    return Err(CompileError::plain(format!(
                        "`试` 接住的名字 `{catch_name}` 重复声明"
                    )));
                }
                let slot = frame.slots;
                frame.slots += 1;
                frame.locals.push((catch_name.clone(), slot));
                self.emit(bytecode::SET_HANDLER);
                let target = self.code.len();
                self.u32(0);
                self.u32(slot);
                for statement in body {
                    self.compile_stmt(context, frame, statement)?;
                }
                self.emit(bytecode::POP_HANDLER);
                let to_end = self.emit_jump(bytecode::JUMP);
                let caught = self.code.len() as u32;
                self.patch(target, caught);
                for statement in catch_body {
                    self.compile_stmt(context, frame, statement)?;
                }
                let end = self.code.len() as u32;
                self.patch(to_end, end);
            }
        }
        Ok(())
    }

    fn compile_expr(
        &mut self,
        context: &ModuleContext,
        frame: &FunctionContext,
        expr: &Expr,
    ) -> Result<(), CompileError> {
        match expr {
            Expr::Int(value) => {
                self.emit(bytecode::PUSH_INT);
                self.i64(*value);
            }
            Expr::Str(text) => {
                let index = self.constant(text);
                self.emit(bytecode::PUSH_STR);
                self.u32(index);
            }
            Expr::Var(name) => self.compile_load(context, frame, name)?,
            Expr::Member { base, name } => {
                if context.imports.contains_key(base) {
                    let slot = export_value(context, base, name)?;
                    self.emit(bytecode::LOAD_GLOBAL);
                    self.u32(slot);
                } else {
                    self.compile_load(context, frame, base)?;
                    let index = self.constant(name);
                    self.emit(bytecode::FIELD_GET);
                    self.u32(index);
                }
            }
            Expr::Record {
                module,
                name,
                fields,
            } => {
                let declared = match module {
                    Some(base) => {
                        let Some(dependency) = context.imports.get(base) else {
                            return Err(CompileError::plain(format!(
                                "`{base}` 不是已导入的模块"
                            )));
                        };
                        let Some(fields) = dependency.records.get(name) else {
                            return Err(CompileError::plain(format!(
                                "模块 `{base}` 没有公开物 `{name}`"
                            )));
                        };
                        fields
                    }
                    None => {
                        let Some(fields) = context.records.get(name) else {
                            return Err(CompileError::plain(format!("没有叫 `{name}` 的物")));
                        };
                        fields
                    }
                };
                let written = match module {
                    Some(base) => format!("{base} 之 {name}"),
                    None => name.clone(),
                };
                if declared.len() != fields.len() {
                    return Err(CompileError::plain(format!(
                        "物 `{written}` 有 {} 个字段，这里写了 {} 个",
                        declared.len(),
                        fields.len()
                    )));
                }
                for ((given, _), expected) in fields.iter().zip(declared) {
                    if given != expected {
                        return Err(CompileError::plain(format!(
                            "物 `{written}` 的字段是 `{}`，这里按 `{given}` 写错位了",
                            declared.join("、")
                        )));
                    }
                }
                for (field, value) in fields {
                    let index = self.constant(field);
                    self.emit(bytecode::PUSH_STR);
                    self.u32(index);
                    self.compile_expr(context, frame, value)?;
                }
                let index = self.constant(name);
                self.emit(bytecode::RECORD_NEW);
                self.u32(index);
                self.u32(fields.len() as u32);
            }
            Expr::Unary { op, rhs } => {
                self.compile_expr(context, frame, rhs)?;
                self.emit(match op {
                    UnOp::Neg => bytecode::NEG,
                    UnOp::Not => bytecode::NOT,
                    UnOp::BitNot => bytecode::BNOT,
                });
            }
            Expr::Binary { op, lhs, rhs } => {
                self.compile_expr(context, frame, lhs)?;
                self.compile_expr(context, frame, rhs)?;
                self.emit(match op {
                    BinOp::Add => bytecode::ADD,
                    BinOp::Sub => bytecode::SUB,
                    BinOp::Mul => bytecode::MUL,
                    BinOp::Div => bytecode::DIV,
                    BinOp::Mod => bytecode::MOD,
                    BinOp::Eq => bytecode::EQ,
                    BinOp::Ne => bytecode::NE,
                    BinOp::Lt => bytecode::LT,
                    BinOp::Le => bytecode::LE,
                    BinOp::Gt => bytecode::GT,
                    BinOp::Ge => bytecode::GE,
                    BinOp::And => bytecode::AND,
                    BinOp::Or => bytecode::OR,
                    BinOp::BitAnd => bytecode::BAND,
                    BinOp::BitOr => bytecode::BOR,
                    BinOp::BitXor => bytecode::BXOR,
                    BinOp::Shl => bytecode::SHL,
                    BinOp::Shr => bytecode::SHR,
                });
            }
            Expr::Call { callee, args } => {
                self.compile_call(context, frame, callee, args)?;
            }
            Expr::Unsure => {
                self.emit(bytecode::PUSH_UNSURE);
            }
        }
        Ok(())
    }

    fn compile_load(
        &mut self,
        context: &ModuleContext,
        frame: &FunctionContext,
        name: &str,
    ) -> Result<(), CompileError> {
        if let Some((_, slot)) = frame.locals.iter().rev().find(|(local, _)| local == name) {
            self.emit(bytecode::LOAD);
            self.u32(*slot);
        } else if let Some(slot) = context.globals.get(name) {
            self.emit(bytecode::LOAD_GLOBAL);
            self.u32(*slot);
        } else {
            return Err(CompileError::plain(format!("未定义的名字 `{name}`")));
        }
        Ok(())
    }

    fn compile_call(
        &mut self,
        context: &ModuleContext,
        frame: &FunctionContext,
        callee: &Callee,
        args: &[Expr],
    ) -> Result<(), CompileError> {
        match callee {
            Callee::Name(name) => {
                if let Some((arity, opcode)) = builtin(name) {
                    expect_arity(name, args.len(), arity)?;
                    for argument in args {
                        self.compile_expr(context, frame, argument)?;
                    }
                    self.emit(opcode);
                    return Ok(());
                }
                let Some((index, params)) = context.functions.get(name) else {
                    return Err(CompileError::plain(format!("没有叫 `{name}` 的做法")));
                };
                expect_arity(name, args.len(), *params)?;
                for argument in args {
                    self.compile_expr(context, frame, argument)?;
                }
                self.emit(bytecode::CALL);
                self.u32(*index);
            }
            Callee::Member { base, name } => {
                let Some(module) = context.imports.get(base) else {
                    return Err(CompileError::plain(format!(
                        "`{base}` 不是已导入的模块"
                    )));
                };
                let Some(Export::Function(index)) = module.exports.get(name) else {
                    return Err(CompileError::plain(format!(
                        "模块 `{base}` 没有公开做法 `{name}`"
                    )));
                };
                let params = self.functions[*index as usize].params as usize;
                expect_arity(name, args.len(), params)?;
                for argument in args {
                    self.compile_expr(context, frame, argument)?;
                }
                self.emit(bytecode::CALL);
                self.u32(*index);
            }
        }
        Ok(())
    }

    fn reserve_function(&mut self, name: String) -> u32 {
        let index = self.functions.len() as u32;
        self.functions.push(Function {
            name,
            params: 0,
            slots: 0,
            entry: 0,
        });
        index
    }

    fn allocate_global(&mut self) -> u32 {
        let slot = self.globals as u32;
        self.globals += 1;
        slot
    }

    fn constant(&mut self, text: &str) -> u32 {
        let index = self.constants.len() as u32;
        self.constants.push(text.to_string());
        index
    }

    fn emit(&mut self, opcode: u8) {
        self.code.push(opcode);
    }

    fn u32(&mut self, value: u32) {
        self.code.extend_from_slice(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.code.extend_from_slice(&value.to_le_bytes());
    }

    fn emit_jump(&mut self, opcode: u8) -> usize {
        self.emit(opcode);
        let operand = self.code.len();
        self.u32(0);
        operand
    }

    fn patch(&mut self, operand: usize, target: u32) {
        self.code[operand..operand + 4].copy_from_slice(&target.to_le_bytes());
    }
}

fn name_taken(context: &ModuleContext, name: &str) -> bool {
    context.globals.contains_key(name) || context.functions.contains_key(name)
}

fn expect_arity(name: &str, actual: usize, expected: usize) -> Result<(), CompileError> {
    if actual == expected {
        Ok(())
    } else {
        Err(CompileError::plain(format!(
            "`{name}` 需要 {expected} 个参数，实际得到 {actual} 个"
        )))
    }
}

/// Built-in services: the Chinese phrase, its argument count and the opcode
/// that performs the work. These phrases are the whole standard library; a
/// program reaches them with the same `以 … 问 …` sentence it uses for its own
/// tasks.
fn builtin(name: &str) -> Option<(usize, u8)> {
    Some(match name {
        "转文" => (1, bytecode::TO_TEXT),
        "此刻" => (0, bytecode::TICKS),
        "退出" => (1, bytecode::EXIT),
        "新建" => (0, bytecode::LIST_NEW),
        "添入" => (2, bytecode::LIST_PUSH),
        "取出" => (2, bytecode::LIST_GET),
        "改存" => (3, bytecode::LIST_SET),
        "连串" => (2, bytecode::LIST_JOIN),
        "长度" => (1, bytecode::LEN),
        "字节" => (2, bytecode::BYTE_AT),
        "截段" => (3, bytecode::SLICE),
        "取字" => (1, bytecode::CHAR),
        "认数" => (1, bytecode::PARSE_INT),
        "是数" => (1, bytecode::IS_NUMBER),
        "读文" => (1, bytecode::READ_FILE),
        "取参" => (1, bytecode::ARG),
        "新建缓冲" => (0, bytecode::LIST_NEW),
        "追加字节" => (2, bytecode::LIST_PUSH),
        "取字节项" => (2, bytecode::LIST_GET),
        "存字节" => (3, bytecode::LIST_SET),
        "缓冲转文" => (1, bytecode::BUFFER_TEXT),
        "错误" => (1, bytecode::ERROR_NEW),
        "是错" => (1, bytecode::ERROR_IS),
        "错因" => (1, bytecode::ERROR_TEXT),
        "读内存" => (2, bytecode::MEM_READ),
        "写内存" => (3, bytecode::MEM_WRITE),
        "读端口" => (2, bytecode::PORT_IN),
        "写端口" => (3, bytecode::PORT_OUT),
        "开中断" => (0, bytecode::INT_ON),
        "关中断" => (0, bytecode::INT_OFF),
        "装中断表" => (1, bytecode::LOAD_IDT),
        "停机" => (0, bytecode::MACHINE_HALT),
        _ => return None,
    })
}

fn export_value(context: &ModuleContext, base: &str, name: &str) -> Result<u32, CompileError> {
    let Some(module) = context.imports.get(base) else {
        return Err(CompileError::plain(format!(
            "`{base}` 不是已导入的模块"
        )));
    };
    match module.exports.get(name) {
        Some(Export::Value(slot)) => Ok(*slot),
        Some(Export::Function(_)) => Err(CompileError::plain(format!(
            "`{base}.{name}` 是做法，不是值"
        ))),
        None => Err(CompileError::plain(format!(
            "模块 `{base}` 未导出 `{name}`"
        ))),
    }
}
