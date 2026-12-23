//! Stack bytecode and the compiled chunk representation.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::Param;

/// Sentinel for "no target" in handler jumps.
pub const NO_TARGET: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub enum Op {
    Const(u32),
    Undefined,
    Null,
    True,
    False,
    Hole,
    Pop,
    Dup,
    Dup2,
    Swap,
    Nip,

    GetVar(u32),
    SetVar(u32),
    InitVar(u32),
    DeclareVar(u32),
    DeleteVar(u32),
    TypeOfVar(u32),
    TypeOf,

    GetProp(u32),
    SetProp(u32),
    GetElem,
    SetElem,
    DeleteProp(u32),
    DeleteElem,

    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Neg,
    Pos,
    Not,
    BitNot,
    Eq,
    Neq,
    StrictEq,
    StrictNeq,
    Lt,
    Gt,
    Le,
    Ge,
    In,
    InstanceOf,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,

    Jump(u32),
    JumpAbrupt(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    JumpIfNotUndefined(u32),
    JumpIfNullish(u32),
    JumpIfNotNullish(u32),
    OptChainJump(u32),
    OptCallJump(u32),

    Call(u32),
    CallMethod(u32, u32),
    CallElem(u32),
    CallArray,
    CallMethodArray(u32),
    CallElemArray,
    New(u32),
    NewArray,
    Return,
    This,
    Await,
    Yield,
    YieldStar,

    PushEnv,
    PopEnv,
    RefreshEnv,

    ArrayNew,
    ArrayPush,
    ArraySpread,
    ObjectNew,
    ObjectSet,
    ObjectSetGetter,
    ObjectSetSetter,
    ObjectSpread,
    DefineMethod,
    DefineGetter,
    DefineSetter,

    Closure(u32),
    ClassCreate(u32),
    RegExp(u32, u32),

    UpdateProp(u32, i8, bool),
    UpdateElem(i8, bool),

    TryBegin { catch: u32, catch_end: u32, finally: u32, end: u32 },
    TryEnd,
    FinallyEnd,
    Throw,

    ForInKeys,
    ForOfInit,
    ForOfNext(u32),
    RestArgs(u32),
    ArgAt(u32),
    SliceFrom(u32),
    ObjectRest(u32),

    GetSuperProp(u32),
    SuperCall(u32),
    SuperCallArray,
}

#[derive(Clone)]
pub struct FuncTemplate {
    pub name: String,
    pub params: Vec<Param>,
    pub chunk: Rc<Chunk>,
    pub is_arrow: bool,
    pub is_class: bool,
    pub is_derived: bool,
    pub is_async: bool,
    pub is_generator: bool,
    pub bind_name: bool,
    pub arity: u32,
}

impl core::fmt::Debug for FuncTemplate {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "FuncTemplate({})", self.name)
    }
}

#[derive(Clone, Debug)]
pub enum Constant {
    Number(f64),
    Str(String),
    Func(Rc<FuncTemplate>),
}

pub struct Chunk {
    pub code: Vec<Op>,
    pub lines: Vec<u32>,
    pub constants: Vec<Constant>,
    /// Top-level script chunks return their completion value instead of
    /// requiring an explicit `return`.
    pub is_script: bool,
}

impl core::fmt::Debug for Chunk {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Chunk({} ops)", self.code.len())
    }
}

impl Chunk {
    pub fn new(is_script: bool) -> Chunk {
        Chunk {
            code: Vec::new(),
            lines: Vec::new(),
            constants: Vec::new(),
            is_script,
        }
    }

    pub fn constant(&mut self, value: Constant) -> u32 {
        // Deduplicate the simple constants; functions always get a fresh slot.
        match &value {
            Constant::Number(number) => {
                for (index, existing) in self.constants.iter().enumerate() {
                    if let Constant::Number(other) = existing {
                        if other.to_bits() == number.to_bits() {
                            return index as u32;
                        }
                    }
                }
            }
            Constant::Str(text) => {
                for (index, existing) in self.constants.iter().enumerate() {
                    if let Constant::Str(other) = existing {
                        if other == text {
                            return index as u32;
                        }
                    }
                }
            }
            Constant::Func(_) => {}
        }
        self.constants.push(value);
        (self.constants.len() - 1) as u32
    }

    pub fn string(&mut self, text: &str) -> u32 {
        self.constant(Constant::Str(text.into()))
    }

    pub fn emit(&mut self, op: Op, line: u32) -> usize {
        let at = self.code.len();
        self.code.push(op);
        self.lines.push(line);
        at
    }

    pub fn here(&self) -> u32 {
        self.code.len() as u32
    }

    pub fn patch(&mut self, at: usize, target: u32) {
        let replacement = match &self.code[at] {
            Op::Jump(_) => Op::Jump(target),
            Op::JumpAbrupt(_) => Op::JumpAbrupt(target),
            Op::JumpIfFalse(_) => Op::JumpIfFalse(target),
            Op::JumpIfTrue(_) => Op::JumpIfTrue(target),
            Op::JumpIfNotUndefined(_) => Op::JumpIfNotUndefined(target),
            Op::JumpIfNullish(_) => Op::JumpIfNullish(target),
            Op::JumpIfNotNullish(_) => Op::JumpIfNotNullish(target),
            Op::OptChainJump(_) => Op::OptChainJump(target),
            Op::OptCallJump(_) => Op::OptCallJump(target),
            Op::ForOfNext(_) => Op::ForOfNext(target),
            _ => return,
        };
        self.code[at] = replacement;
    }
}
