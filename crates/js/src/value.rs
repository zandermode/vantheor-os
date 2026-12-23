//! Runtime values: primitives, objects, functions and lexical environments.
//!
//! Objects are `Rc<RefCell<Object>>` so closures, prototype chains and
//! property references share identity cheaply. Reference cycles therefore stay
//! alive until the engine is dropped; a page creates one engine and drops it on
//! navigation, so the boundary is "per-document lifetime, no cycle collector".

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt;

use crate::ast::{Param, Pattern};
use crate::bytecode::Chunk;
use crate::numfmt;

pub type ObjRef = Rc<RefCell<Object>>;
pub type EnvRef = Rc<RefCell<Env>>;

#[derive(Clone)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    Str(Rc<str>),
    Object(ObjRef),
    /// Internal array hole; reading one yields `undefined`.
    Hole,
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Undefined => write!(f, "undefined"),
            Value::Null => write!(f, "null"),
            Value::Bool(v) => write!(f, "{v}"),
            Value::Number(v) => write!(f, "{v}"),
            Value::Str(v) => write!(f, "{v:?}"),
            Value::Object(_) => write!(f, "<object>"),
            Value::Hole => write!(f, "<hole>"),
        }
    }
}

impl Value {
    pub fn str(text: impl Into<Rc<str>>) -> Value {
        Value::Str(text.into())
    }

    pub fn from_string(text: String) -> Value {
        Value::Str(Rc::from(text))
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null | Value::Hole => false,
            Value::Bool(v) => *v,
            Value::Number(v) => *v != 0.0 && !v.is_nan(),
            Value::Str(text) => !text.is_empty(),
            Value::Object(_) => true,
        }
    }

    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Undefined | Value::Hole => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::Str(_) => "string",
            Value::Object(obj) => {
                let borrowed = obj.borrow();
                match &borrowed.kind {
                    ObjKind::Function(_) => "function",
                    ObjKind::Symbol(_, _) => "symbol",
                    _ => "object",
                }
            }
        }
    }

    pub fn strict_eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Undefined, Value::Undefined)
            | (Value::Undefined, Value::Hole)
            | (Value::Hole, Value::Undefined)
            | (Value::Hole, Value::Hole)
            | (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn same_value_zero(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => {
                if a.is_nan() && b.is_nan() {
                    true
                } else {
                    a == b
                }
            }
            _ => self.strict_eq(other),
        }
    }

    pub fn as_object(&self) -> Option<ObjRef> {
        match self {
            Value::Object(obj) => Some(obj.clone()),
            _ => None,
        }
    }

    pub fn is_callable(&self) -> bool {
        matches!(self, Value::Object(obj) if matches!(obj.borrow().kind, ObjKind::Function(_)))
    }

    /// Primitive-only string conversion; objects go through the VM's ToPrimitive.
    pub fn primitive_to_string(&self) -> String {
        match self {
            Value::Undefined | Value::Hole => "undefined".to_string(),
            Value::Null => "null".to_string(),
            Value::Bool(true) => "true".to_string(),
            Value::Bool(false) => "false".to_string(),
            Value::Number(v) => numfmt::number_to_string(*v),
            Value::Str(text) => text.to_string(),
            Value::Object(obj) => match &obj.borrow().kind {
                ObjKind::Symbol(_, description) => format!("Symbol({description})"),
                _ => "[object Object]".to_string(),
            },
        }
    }
}

#[derive(Clone)]
pub struct Prop {
    pub key: String,
    pub value: Value,
    pub get: Option<Value>,
    pub set: Option<Value>,
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

impl Prop {
    pub fn data(key: impl Into<String>, value: Value) -> Prop {
        Prop {
            key: key.into(),
            value,
            get: None,
            set: None,
            writable: true,
            enumerable: true,
            configurable: true,
        }
    }

    pub fn method(key: impl Into<String>, value: Value) -> Prop {
        Prop {
            key: key.into(),
            value,
            get: None,
            set: None,
            writable: true,
            enumerable: false,
            configurable: true,
        }
    }

    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }
}

pub enum ObjKind {
    Ordinary,
    Array(Vec<Value>),
    Arguments(Vec<Value>),
    Function(Rc<Function>),
    Error,
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
    Date(f64),
    RegExp(Rc<crate::regex::Regex>),
    Iterator(IteratorState),
    /// Primitive wrapper produced by `Object(primitive)` / `new Number(x)`.
    Boxed(Value),
    /// A unique symbol with a monotonic identity and a printable description.
    Symbol(u64, String),
    /// A Promise: state plus queued reactions and suspended `await` waiters.
    Promise(PromiseData),
    /// A suspended generator: its frame and operand stack live here between
    /// `next()` calls.
    Generator(GeneratorState),
}

#[derive(Clone)]
pub enum PromiseState {
    Pending,
    Fulfilled(Value),
    Rejected(Value),
}

pub struct PromiseReaction {
    pub on_fulfilled: Option<Value>,
    pub on_rejected: Option<Value>,
    pub result: ObjRef,
}

pub struct PromiseData {
    pub state: PromiseState,
    pub reactions: Vec<PromiseReaction>,
    /// `await` continuations waiting for this promise to settle.
    pub waiters: Vec<PromiseWaiter>,
    /// `finally` callbacks registered while the promise was still pending.
    pub finalizers: Vec<(Value, ObjRef)>,
}

pub struct PromiseWaiter {
    pub continuation: usize,
    pub on_reject: bool,
}

pub struct GeneratorState {
    pub suspended: Option<(crate::vm::Frame, Vec<Value>)>,
    pub started: bool,
    pub done: bool,
}

pub enum IteratorState {
    Indexed { values: Vec<Value>, index: usize },
    Entries { pairs: Vec<(Value, Value)>, index: usize },
    /// A user-visible iterator over a JavaScript array (used by `Array#values`
    /// and friends); shares the backing values.
    Range { start: f64, end: f64, step: f64, current: f64 },
}

pub struct Object {
    pub proto: Option<ObjRef>,
    pub props: Vec<Prop>,
    pub kind: ObjKind,
    pub extensible: bool,
}

impl Object {
    pub fn new(proto: Option<ObjRef>) -> Object {
        Object {
            proto,
            props: Vec::new(),
            kind: ObjKind::Ordinary,
            extensible: true,
        }
    }

    pub fn array(proto: Option<ObjRef>, values: Vec<Value>) -> Object {
        Object {
            proto,
            props: Vec::new(),
            kind: ObjKind::Array(values),
            extensible: true,
        }
    }

    pub fn get_own(&self, key: &str) -> Option<&Prop> {
        self.props.iter().find(|prop| prop.key == key)
    }

    pub fn get_own_mut(&mut self, key: &str) -> Option<&mut Prop> {
        self.props.iter_mut().find(|prop| prop.key == key)
    }

    pub fn define(&mut self, prop: Prop) {
        if let Some(slot) = self.props.iter_mut().find(|item| item.key == prop.key) {
            *slot = prop;
        } else {
            self.props.push(prop);
        }
    }

    pub fn define_data(&mut self, key: &str, value: Value) {
        self.define(Prop::data(key, value));
    }

    pub fn define_method(&mut self, key: &str, value: Value) {
        self.define(Prop::method(key, value));
    }

    pub fn remove(&mut self, key: &str) -> bool {
        if let Some(position) = self.props.iter().position(|prop| prop.key == key) {
            self.props.remove(position);
            true
        } else {
            false
        }
    }

    pub fn is_array(&self) -> bool {
        matches!(self.kind, ObjKind::Array(_))
    }

    pub fn is_callable(&self) -> bool {
        matches!(self.kind, ObjKind::Function(_))
    }

    /// Dense storage for arrays and `arguments`, if this object is one.
    pub fn elements(&self) -> Option<&Vec<Value>> {
        match &self.kind {
            ObjKind::Array(values) | ObjKind::Arguments(values) => Some(values),
            _ => None,
        }
    }

    pub fn elements_mut(&mut self) -> Option<&mut Vec<Value>> {
        match &mut self.kind {
            ObjKind::Array(values) | ObjKind::Arguments(values) => Some(values),
            _ => None,
        }
    }
}

pub type NativeFn = fn(&mut crate::vm::Vm, &Value, &[Value], bool) -> Result<Value, JsError>;

#[derive(Clone)]
pub struct Function {
    pub name: String,
    pub params: Vec<Param>,
    pub body: Option<Rc<Chunk>>,
    pub closure: Option<EnvRef>,
    pub native: Option<NativeFn>,
    pub is_arrow: bool,
    pub is_class: bool,
    pub is_derived: bool,
    pub is_async: bool,
    pub is_generator: bool,
    pub bind_name: bool,
    pub home: Option<ObjRef>,
    pub arity: u32,
    /// Bound receiver for `Function#bind`.
    pub bound_this: Option<Value>,
    pub bound_args: Vec<Value>,
    pub bound_target: Option<Value>,
}

impl Function {
    pub fn native(name: &str, arity: u32, f: NativeFn) -> Rc<Function> {
        Rc::new(Function {
            name: name.to_string(),
            params: Vec::new(),
            body: None,
            closure: None,
            native: Some(f),
            is_arrow: false,
            is_class: false,
            is_derived: false,
            is_async: false,
            is_generator: false,
            bind_name: false,
            home: None,
            arity,
            bound_this: None,
            bound_args: Vec::new(),
            bound_target: None,
        })
    }
}

/// Parses a canonical array index (`"0"`, `"1"`, …); `"01"` and `"-1"` are
/// ordinary property names, as in JavaScript.
pub fn array_index(key: &str) -> Option<usize> {
    if key.is_empty() || key.len() > 10 {
        return None;
    }
    let bytes = key.as_bytes();
    if bytes[0] == b'0' {
        return if key.len() == 1 { Some(0) } else { None };
    }
    let mut value: usize = 0;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + (byte - b'0') as usize;
    }
    if value < u32::MAX as usize {
        Some(value)
    } else {
        None
    }
}

pub struct Env {
    pub parent: Option<EnvRef>,
    pub vars: Vec<(String, Value)>,
    pub this_binding: Option<Value>,
}

impl Env {
    pub fn new(parent: Option<EnvRef>) -> EnvRef {
        Rc::new(RefCell::new(Env {
            parent,
            vars: Vec::new(),
            this_binding: None,
        }))
    }

    pub fn lookup(env: &EnvRef, name: &str) -> Option<Value> {
        let mut cursor = Some(env.clone());
        while let Some(current) = cursor {
            let borrowed = current.borrow();
            if let Some((_, value)) = borrowed.vars.iter().rev().find(|(key, _)| key == name) {
                return Some(value.clone());
            }
            cursor = borrowed.parent.clone();
        }
        None
    }

    pub fn assign(env: &EnvRef, name: &str, value: &Value) -> bool {
        let mut cursor = Some(env.clone());
        while let Some(current) = cursor {
            let mut borrowed = current.borrow_mut();
            if let Some((_, slot)) = borrowed.vars.iter_mut().rev().find(|(key, _)| key == name) {
                *slot = value.clone();
                return true;
            }
            let parent = borrowed.parent.clone();
            drop(borrowed);
            cursor = parent;
        }
        false
    }

    pub fn declare(env: &EnvRef, name: &str, value: Value) {
        let mut borrowed = env.borrow_mut();
        if let Some((_, slot)) = borrowed.vars.iter_mut().rev().find(|(key, _)| key == name) {
            *slot = value;
        } else {
            borrowed.vars.push((name.to_string(), value));
        }
    }

    pub fn declare_if_absent(env: &EnvRef, name: &str, value: Value) {
        let mut borrowed = env.borrow_mut();
        if !borrowed.vars.iter().any(|(key, _)| key == name) {
            borrowed.vars.push((name.to_string(), value));
        }
    }

    pub fn this_value(env: &EnvRef) -> Value {
        let mut cursor = Some(env.clone());
        while let Some(current) = cursor {
            let borrowed = current.borrow();
            if let Some(value) = &borrowed.this_binding {
                return value.clone();
            }
            cursor = borrowed.parent.clone();
        }
        Value::Undefined
    }
}

/// A thrown JavaScript value.
#[derive(Clone)]
pub struct JsError {
    pub value: Value,
}

impl JsError {
    pub fn new(value: Value) -> JsError {
        JsError { value }
    }

    pub fn message(&self) -> String {
        match &self.value {
            Value::Object(obj) => {
                let borrowed = obj.borrow();
                let name = borrowed
                    .get_own("name")
                    .map(|prop| prop.value.primitive_to_string());
                let message = borrowed
                    .get_own("message")
                    .map(|prop| prop.value.primitive_to_string());
                match (name, message) {
                    (Some(name), Some(message)) if !message.is_empty() => {
                        format!("{name}: {message}")
                    }
                    (Some(name), _) => name,
                    (_, Some(message)) => message,
                    _ => "[object Object]".to_string(),
                }
            }
            other => other.primitive_to_string(),
        }
    }
}

impl fmt::Debug for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JsError({})", self.message())
    }
}

/// Clones a pattern's plain binding names, used for hoisting and scoping.
pub fn pattern_names(pattern: &Pattern, out: &mut Vec<String>) {
    match pattern {
        Pattern::Name(name) => out.push(name.clone()),
        Pattern::Array(elems) => {
            for elem in elems {
                if let Some(target) = &elem.target {
                    pattern_names(target, out);
                }
            }
        }
        Pattern::Object(props) => {
            for prop in props {
                pattern_names(&prop.value, out);
            }
        }
    }
}
