//! The bytecode virtual machine and runtime object model.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::ast::Pattern;
use crate::bytecode::*;
use crate::compiler;
#[allow(unused_imports)]
use crate::math::F64Ext;
use crate::numfmt;
use crate::parser;
use crate::value::*;

pub struct Builtins {
    pub object_proto: ObjRef,
    pub function_proto: ObjRef,
    pub array_proto: ObjRef,
    pub string_proto: ObjRef,
    pub number_proto: ObjRef,
    pub boolean_proto: ObjRef,
    pub error_proto: ObjRef,
    pub type_error_proto: ObjRef,
    pub range_error_proto: ObjRef,
    pub reference_error_proto: ObjRef,
    pub syntax_error_proto: ObjRef,
    pub map_proto: ObjRef,
    pub set_proto: ObjRef,
    pub date_proto: ObjRef,
    pub regexp_proto: ObjRef,
    pub iterator_proto: ObjRef,
    pub promise_proto: ObjRef,
    pub generator_proto: ObjRef,
    pub symbol_proto: ObjRef,
}

impl Builtins {
    fn dummy() -> Builtins {
        let object = Rc::new(RefCell::new(Object::new(None)));
        Builtins {
            object_proto: object.clone(),
            function_proto: object.clone(),
            array_proto: object.clone(),
            string_proto: object.clone(),
            number_proto: object.clone(),
            boolean_proto: object.clone(),
            error_proto: object.clone(),
            type_error_proto: object.clone(),
            range_error_proto: object.clone(),
            reference_error_proto: object.clone(),
            syntax_error_proto: object.clone(),
            map_proto: object.clone(),
            set_proto: object.clone(),
            date_proto: object.clone(),
            regexp_proto: object.clone(),
            iterator_proto: object.clone(),
            promise_proto: object.clone(),
            generator_proto: object.clone(),
            symbol_proto: object,
        }
    }
}

pub struct Handler {
    start: u32,
    end: u32,
    catch: u32,
    catch_end: u32,
    finally: u32,
    stack_len: usize,
    env: EnvRef,
}

#[derive(Clone)]
enum Completion {
    Throw(Value),
    Return(Value),
    Jump(u32),
}

struct Pending {
    kind: Completion,
    ip: usize,
}

pub struct Frame {
    chunk: Rc<Chunk>,
    ip: usize,
    env: EnvRef,
    stack_base: usize,
    handlers: Vec<Handler>,
    pending: Vec<Pending>,
    func: Option<Rc<Function>>,
    args: Vec<Value>,
    /// The object a `new` call created; a constructor returning a primitive
    /// yields this object instead.
    construct_this: Option<Value>,
    /// For an async function call, the promise returned to the caller. Its
    /// resolution is driven by this frame's return value or uncaught throw.
    async_promise: Option<ObjRef>,
    /// For a generator body frame, the generator object that owns it.
    generator: Option<ObjRef>,
    /// Iterator currently delegated to by `yield*`.
    yield_star: Option<Value>,
}

/// A microtask queued by a promise reaction, a thenable adoption or an `await`
/// resumption.
pub enum PromiseJob {
    Reaction {
        reaction: PromiseReaction,
        fulfilled: bool,
        value: Value,
    },
    Thenable {
        promise: ObjRef,
        thenable: Value,
        then_fn: Value,
    },
    ResumeAsync {
        continuation: usize,
        fulfilled: bool,
        value: Value,
    },
    Finally {
        callback: Value,
        result: ObjRef,
        fulfilled: bool,
        value: Value,
    },
}

/// A suspended async frame waiting on a promise.
pub struct AsyncContinuation {
    frame: Frame,
    stack: Vec<Value>,
}

pub struct Vm {
    pub globals: EnvRef,
    pub global_obj: ObjRef,
    pub stack: Vec<Value>,
    frames: Vec<Frame>,
    pub builtins: Builtins,
    pub output: Vec<String>,
    pub step_count: u64,
    pub step_limit: u64,
    pub clock: Option<Box<dyn Fn() -> f64>>,
    pub depth_limit: usize,
    pub pending_promise_jobs: Vec<PromiseJob>,
    async_continuations: Vec<Option<AsyncContinuation>>,
    generator_yielded: bool,
    /// Property key of the well-known `Symbol.iterator` symbol.
    pub symbol_iterator: String,
}

impl Vm {
    pub fn new() -> Vm {
        let globals = Env::new(None);
        let global_obj = Rc::new(RefCell::new(Object::new(None)));
        let mut vm = Vm {
            globals,
            global_obj,
            stack: Vec::new(),
            frames: Vec::new(),
            builtins: Builtins::dummy(),
            output: Vec::new(),
            step_count: 0,
            step_limit: 20_000_000,
            clock: None,
            depth_limit: 1000,
            pending_promise_jobs: Vec::new(),
            async_continuations: Vec::new(),
            generator_yielded: false,
            symbol_iterator: String::new(),
        };
        vm.builtins = crate::builtins::create();
        let object_proto = vm.builtins.object_proto.clone();
        vm.global_obj.borrow_mut().proto = Some(object_proto);
        vm.globals.borrow_mut().this_binding = Some(Value::Object(vm.global_obj.clone()));
        crate::builtins::install(&mut vm);
        vm
    }

    pub fn new_array(&self, values: Vec<Value>) -> Value {
        Value::Object(Rc::new(RefCell::new(Object::array(
            Some(self.builtins.array_proto.clone()),
            values,
        ))))
    }

    pub fn new_object(&self) -> ObjRef {
        Rc::new(RefCell::new(Object::new(Some(
            self.builtins.object_proto.clone(),
        ))))
    }

    pub fn now_millis(&self) -> f64 {
        match &self.clock {
            Some(clock) => clock(),
            None => 0.0,
        }
    }

    pub fn new_iterator(&self, state: IteratorState) -> Value {
        Value::Object(Rc::new(RefCell::new(Object {
            proto: Some(self.builtins.iterator_proto.clone()),
            props: Vec::new(),
            kind: ObjKind::Iterator(state),
            extensible: true,
        })))
    }

    pub fn eval(&mut self, source: &str) -> Result<Value, JsError> {
        self.eval_named(source, "<script>")
    }

    pub fn eval_named(&mut self, source: &str, name: &str) -> Result<Value, JsError> {
        let program = match parser::parse_program(source) {
            Ok(program) => program,
            Err(message) => {
                let mut error = self.syntax_error(&format!("{name}: {message}"));
                if let Value::Object(obj) = &mut error.value {
                    let _ = obj;
                }
                return Err(error);
            }
        };
        let chunk = match compiler::compile_program(&program) {
            Ok(chunk) => chunk,
            Err(message) => return Err(self.syntax_error(&format!("{name}: {message}"))),
        };
        let base = self.frames.len();
        self.frames.push(Frame {
            chunk,
            ip: 0,
            env: self.globals.clone(),
            stack_base: self.stack.len(),
            handlers: Vec::new(),
            pending: Vec::new(),
            func: None,
            args: Vec::new(),
            construct_this: None,
            async_promise: None,
            generator: None,
            yield_star: None,
        });
        let result = self.run_until(base);
        // Run queued promise jobs after the script completes.
        let jobs_result = self.drain_jobs();
        match result {
            Ok(value) => {
                jobs_result?;
                Ok(value)
            }
            Err(error) => Err(error),
        }
    }

    /// Collects and clears the console output produced so far.
    pub fn take_output(&mut self) -> Vec<String> {
        core::mem::take(&mut self.output)
    }

    pub fn set_step_limit(&mut self, limit: u64) {
        self.step_limit = limit;
    }

    // ----------------------------------------------------------------- errors

    fn stack_trace(&self, name: &str, message: &str) -> String {
        let mut out = if message.is_empty() {
            name.to_string()
        } else {
            format!("{name}: {message}")
        };
        for frame in self.frames.iter().rev() {
            let label = match &frame.func {
                Some(func) if !func.name.is_empty() => func.name.clone(),
                Some(_) => "<anonymous>".to_string(),
                None => "<script>".to_string(),
            };
            out.push_str(&format!("\n    at {label}"));
        }
        out
    }

    pub fn make_error(&mut self, proto: ObjRef, name: &str, message: &str) -> Value {
        let obj = Rc::new(RefCell::new(Object::new(Some(proto))));
        let trace = self.stack_trace(name, message);
        {
            let mut borrowed = obj.borrow_mut();
            borrowed.define(Prop::method("name", Value::str(name)));
            borrowed.define(Prop::method("message", Value::from_string(message.to_string())));
            borrowed.define(Prop::method("stack", Value::from_string(trace)));
        }
        Value::Object(obj)
    }

    pub fn error_from_proto(&mut self, proto: &ObjRef, name: &str, message: &str) -> JsError {
        JsError::new(self.make_error(proto.clone(), name, message))
    }

    pub fn type_error(&mut self, message: &str) -> JsError {
        let proto = self.builtins.type_error_proto.clone();
        self.error_from_proto(&proto, "TypeError", message)
    }

    pub fn range_error(&mut self, message: &str) -> JsError {
        let proto = self.builtins.range_error_proto.clone();
        self.error_from_proto(&proto, "RangeError", message)
    }

    pub fn reference_error(&mut self, message: &str) -> JsError {
        let proto = self.builtins.reference_error_proto.clone();
        self.error_from_proto(&proto, "ReferenceError", message)
    }

    pub fn syntax_error(&mut self, message: &str) -> JsError {
        let proto = self.builtins.syntax_error_proto.clone();
        self.error_from_proto(&proto, "SyntaxError", message)
    }

    // --------------------------------------------------------------- conversion

    pub fn to_boolean(value: &Value) -> bool {
        value.truthy()
    }

    pub fn to_primitive(&mut self, value: &Value, hint: &str) -> Result<Value, JsError> {
        let obj = match value {
            Value::Object(obj) => obj.clone(),
            other => return Ok(other.clone()),
        };
        let order: [&str; 2] = if hint == "string" {
            ["toString", "valueOf"]
        } else {
            ["valueOf", "toString"]
        };
        for name in order {
            let method = self.get_property(value, name)?;
            if method.is_callable() {
                let result = self.call_value(&method, value.clone(), &[])?;
                if !matches!(result, Value::Object(_)) {
                    return Ok(result);
                }
            }
        }
        let _ = obj;
        Err(self.type_error("无法把对象转换为原始值"))
    }

    pub fn to_number(&mut self, value: &Value) -> Result<f64, JsError> {
        match value {
            Value::Undefined | Value::Hole => Ok(f64::NAN),
            Value::Null => Ok(0.0),
            Value::Bool(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
            Value::Number(number) => Ok(*number),
            Value::Str(text) => Ok(numfmt::parse_number(text).unwrap_or(f64::NAN)),
            Value::Object(_) => {
                let primitive = self.to_primitive(value, "number")?;
                self.to_number(&primitive)
            }
        }
    }

    pub fn to_string(&mut self, value: &Value) -> Result<String, JsError> {
        match value {
            Value::Object(_) => {
                let primitive = self.to_primitive(value, "string")?;
                Ok(primitive.primitive_to_string())
            }
            other => Ok(other.primitive_to_string()),
        }
    }

    pub fn to_property_key(&mut self, value: &Value) -> Result<String, JsError> {
        if let Value::Object(obj) = value {
            let symbol = {
                let borrowed = obj.borrow();
                match &borrowed.kind {
                    ObjKind::Symbol(id, _) => Some(format!("@@sym#{id}")),
                    _ => None,
                }
            };
            if let Some(key) = symbol {
                return Ok(key);
            }
        }
        self.to_string(value)
    }

    pub fn to_integer(&mut self, value: &Value) -> Result<f64, JsError> {
        let number = self.to_number(value)?;
        if number.is_nan() {
            Ok(0.0)
        } else if number.is_infinite() {
            Ok(number)
        } else {
            Ok(number.trunc())
        }
    }

    pub fn to_int32(&mut self, value: &Value) -> Result<i32, JsError> {
        let number = self.to_number(value)?;
        if !number.is_finite() || number == 0.0 {
            return Ok(0);
        }
        let truncated = number.trunc();
        let modulo = truncated.rem_euclid(4294967296.0);
        let unsigned = modulo as u32;
        Ok(unsigned as i32)
    }

    pub fn to_uint32(&mut self, value: &Value) -> Result<u32, JsError> {
        Ok(self.to_int32(value)? as u32)
    }

    // -------------------------------------------------------------------- calls

    fn resolve_function(&mut self, callee: &Value) -> Result<(ObjRef, Rc<Function>), JsError> {
        match callee {
            Value::Object(obj) => {
                let func = {
                    let borrowed = obj.borrow();
                    match &borrowed.kind {
                        ObjKind::Function(func) => Some(func.clone()),
                        _ => None,
                    }
                };
                match func {
                    Some(func) => Ok((obj.clone(), func)),
                    None => Err(self.type_error("值不是函数")),
                }
            }
            _ => Err(self.type_error("值不是函数")),
        }
    }

    pub fn call_value(
        &mut self,
        callee: &Value,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let (obj, func) = self.resolve_function(callee)?;
        if let Some(target) = &func.bound_target {
            let mut combined = func.bound_args.clone();
            combined.extend_from_slice(args);
            let bound_this = func.bound_this.clone().unwrap_or(Value::Undefined);
            return self.call_value(target, bound_this, &combined);
        }
        let this = match &func.bound_this {
            Some(bound) if func.bound_target.is_none() && func.native.is_some() => bound.clone(),
            _ => this,
        };
        if let Some(native) = func.native {
            return native(self, &this, args, false);
        }
        if func.is_class {
            return Err(self.type_error("类构造函数必须使用 new 调用"));
        }
        self.invoke_js(obj, func, this, args)
    }

    pub fn construct_value(&mut self, callee: &Value, args: &[Value]) -> Result<Value, JsError> {
        let (obj, func) = self.resolve_function(callee)?;
        if let Some(target) = &func.bound_target {
            let mut combined = func.bound_args.clone();
            combined.extend_from_slice(args);
            return self.construct_value(target, &combined);
        }
        if func.is_arrow {
            return Err(self.type_error("箭头函数不能作为构造函数"));
        }
        if let Some(native) = func.native {
            return native(self, &Value::Undefined, args, true);
        }
        let prototype = self.function_prototype(&obj, &func);
        let this_obj = Rc::new(RefCell::new(Object::new(Some(prototype))));
        let this_value = Value::Object(this_obj);
        let result = self.invoke_js(obj, func, this_value.clone(), args)?;
        if matches!(result, Value::Object(_)) {
            Ok(result)
        } else {
            Ok(this_value)
        }
    }

    /// Calls a constructor on an existing `this`, which is what `super(...)`
    /// does inside a derived class constructor.
    pub fn call_super_constructor(
        &mut self,
        callee: &Value,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let (obj, func) = self.resolve_function(callee)?;
        if let Some(native) = func.native {
            return native(self, &this, args, true);
        }
        self.invoke_js(obj, func, this, args)
    }

    fn function_prototype(&mut self, obj: &ObjRef, func: &Rc<Function>) -> ObjRef {
        let existing = {
            let borrowed = obj.borrow();
            borrowed
                .get_own("prototype")
                .and_then(|prop| prop.value.as_object())
        };
        if let Some(proto) = existing {
            return proto;
        }
        if func.is_arrow {
            return self.builtins.object_proto.clone();
        }
        let proto = Rc::new(RefCell::new(Object::new(Some(
            self.builtins.object_proto.clone(),
        ))));
        {
            let mut borrowed = proto.borrow_mut();
            borrowed.define(Prop {
                key: "constructor".to_string(),
                value: Value::Object(obj.clone()),
                get: None,
                set: None,
                writable: true,
                enumerable: false,
                configurable: true,
            });
        }
        {
            let mut borrowed = obj.borrow_mut();
            borrowed.define(Prop {
                key: "prototype".to_string(),
                value: Value::Object(proto.clone()),
                get: None,
                set: None,
                writable: true,
                enumerable: false,
                configurable: false,
            });
        }
        proto
    }

    fn invoke_js(
        &mut self,
        callee_obj: ObjRef,
        func: Rc<Function>,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        if self.frames.len() >= self.depth_limit {
            return Err(self.range_error("调用栈溢出"));
        }
        let env = self.build_call_env(callee_obj.clone(), &func, this.clone(), args);
        if func.is_generator {
            return self.make_generator(callee_obj, func, env, args);
        }
        if func.is_async {
            let promise = self.new_promise();
            let mut frame = self.make_frame(callee_obj, func, env, args, None)?;
            frame.async_promise = Some(promise);
            let base = self.frames.len();
            self.frames.push(frame);
            return self.run_until(base);
        }
        let mut frame = self.make_frame(callee_obj, func, env, args, None)?;
        frame.stack_base = self.stack.len();
        self.frames.push(frame);
        let base = self.frames.len() - 1;
        self.run_until(base)
    }

    fn make_frame(
        &mut self,
        _callee_obj: ObjRef,
        func: Rc<Function>,
        env: EnvRef,
        args: &[Value],
        construct_this: Option<Value>,
    ) -> Result<Frame, JsError> {
        if self.frames.len() >= self.depth_limit {
            return Err(self.range_error("调用栈溢出"));
        }
        let Some(chunk) = func.body.clone() else {
            return Err(self.type_error("函数没有可执行体"));
        };
        Ok(Frame {
            chunk,
            ip: 0,
            env,
            stack_base: self.stack.len(),
            handlers: Vec::new(),
            pending: Vec::new(),
            func: Some(func),
            args: args.to_vec(),
            construct_this,
            async_promise: None,
            generator: None,
            yield_star: None,
        })
    }

    fn make_generator(
        &mut self,
        _callee_obj: ObjRef,
        func: Rc<Function>,
        env: EnvRef,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let frame = self.make_frame(_callee_obj, func, env, args, None)?;
        let generator = Rc::new(RefCell::new(Object {
            proto: Some(self.builtins.generator_proto.clone()),
            props: Vec::new(),
            kind: ObjKind::Generator(GeneratorState {
                suspended: Some((frame, Vec::new())),
                started: false,
                done: false,
            }),
            extensible: true,
        }));
        // The body frame keeps a handle on its generator so `yield` can park it.
        if let ObjKind::Generator(state) = &mut generator.borrow_mut().kind {
            if let Some((frame, _)) = &mut state.suspended {
                frame.generator = Some(generator.clone());
            }
        }
        Ok(Value::Object(generator))
    }

    fn push_js_frame(
        &mut self,
        callee_obj: ObjRef,
        func: Rc<Function>,
        env: EnvRef,
        args: &[Value],
        construct_this: Option<Value>,
    ) -> Result<(), JsError> {
        let frame = self.make_frame(callee_obj, func, env, args, construct_this)?;
        self.frames.push(frame);
        Ok(())
    }

    fn build_call_env(
        &mut self,
        callee_obj: ObjRef,
        func: &Rc<Function>,
        this: Value,
        args: &[Value],
    ) -> EnvRef {
        let closure_env = func
            .closure
            .clone()
            .unwrap_or_else(|| self.globals.clone());
        let env = Env::new(Some(closure_env));
        if !func.is_arrow {
            env.borrow_mut().this_binding = Some(this);
        }
        if func.bind_name && !func.name.is_empty() {
            Env::declare(&env, &func.name, Value::Object(callee_obj));
        }
        if !func.is_arrow {
            let arguments = Rc::new(RefCell::new(Object {
                proto: Some(self.builtins.object_proto.clone()),
                props: Vec::new(),
                kind: ObjKind::Arguments(args.to_vec()),
                extensible: true,
            }));
            Env::declare(&env, "arguments", Value::Object(arguments));
        }
        for (index, param) in func.params.iter().enumerate() {
            if param.rest {
                break;
            }
            if let Pattern::Name(name) = &param.pattern {
                Env::declare(
                    &env,
                    name,
                    args.get(index).cloned().unwrap_or(Value::Undefined),
                );
            }
        }
        env
    }

    /// Performs a call started from bytecode. Native callees run immediately
    /// and leave their result on the stack; JavaScript callees push a frame and
    /// return without recursing, so script recursion costs VM stack instead of
    /// host stack.
    fn call_from_bytecode(
        &mut self,
        callee: &Value,
        this: Value,
        args: Vec<Value>,
    ) -> Result<(), JsError> {
        let (obj, func) = self.resolve_function(callee)?;
        if func.bound_target.is_some() {
            let result = self.call_value(callee, this, &args)?;
            self.push(result);
            return Ok(());
        }
        if let Some(native) = func.native {
            let native_this = match &func.bound_this {
                Some(bound) => bound.clone(),
                None => this,
            };
            let result = native(self, &native_this, &args, false)?;
            self.push(result);
            return Ok(());
        }
        if func.is_class {
            return Err(self.type_error("类构造函数必须使用 new 调用"));
        }
        let env = self.build_call_env(obj.clone(), &func, this.clone(), &args);
        if func.is_generator {
            let generator = self.make_generator(obj, func, env, &args)?;
            self.push(generator);
            return Ok(());
        }
        if func.is_async {
            let promise = self.new_promise();
            let mut frame = self.make_frame(obj, func, env, &args, None)?;
            frame.stack_base = self.stack.len();
            frame.async_promise = Some(promise);
            self.frames.push(frame);
            return Ok(());
        }
        let mut frame = self.make_frame(obj, func, env, &args, None)?;
        frame.stack_base = self.stack.len();
        self.frames.push(frame);
        Ok(())
    }

    fn construct_from_bytecode(
        &mut self,
        callee: &Value,
        args: Vec<Value>,
    ) -> Result<(), JsError> {
        let (obj, func) = self.resolve_function(callee)?;
        if func.bound_target.is_some() {
            let result = self.construct_value(callee, &args)?;
            self.push(result);
            return Ok(());
        }
        if func.is_arrow {
            return Err(self.type_error("箭头函数不能作为构造函数"));
        }
        if let Some(native) = func.native {
            let result = native(self, &Value::Undefined, &args, true)?;
            self.push(result);
            return Ok(());
        }
        let prototype = self.function_prototype(&obj, &func);
        let this_obj = Rc::new(RefCell::new(Object::new(Some(prototype))));
        let this_value = Value::Object(this_obj);
        let env = self.build_call_env(obj.clone(), &func, this_value.clone(), &args);
        self.push_js_frame(obj, func, env, &args, Some(this_value))
    }

    /// Creates a function object from a compiled template in the current
    /// environment.
    fn make_closure(&mut self, template: Rc<FuncTemplate>) -> Value {
        let env = self.frames.last().map(|frame| frame.env.clone());
        let function = Rc::new(Function {
            name: template.name.clone(),
            params: template.params.clone(),
            body: Some(template.chunk.clone()),
            closure: env,
            native: None,
            is_arrow: template.is_arrow,
            is_class: template.is_class,
            is_derived: template.is_derived,
            is_async: template.is_async,
            is_generator: template.is_generator,
            bind_name: template.bind_name,
            home: None,
            arity: template.arity,
            bound_this: None,
            bound_args: Vec::new(),
            bound_target: None,
        });
        let obj = Rc::new(RefCell::new(Object {
            proto: Some(self.builtins.function_proto.clone()),
            props: Vec::new(),
            kind: ObjKind::Function(function),
            extensible: true,
        }));
        Value::Object(obj)
    }

    /// Runs queued microtasks (promise reactions, thenable adoptions, resumed
    /// `await`s) in FIFO order until the queue is empty.
    pub fn drain_jobs(&mut self) -> Result<(), JsError> {
        let mut guard = 0usize;
        while !self.pending_promise_jobs.is_empty() {
            guard += 1;
            if guard > 100_000 {
                self.pending_promise_jobs.clear();
                break;
            }
            let job = self.pending_promise_jobs.remove(0);
            match job {
                PromiseJob::Reaction {
                    reaction,
                    fulfilled,
                    value,
                } => {
                    let handler = if fulfilled {
                        reaction.on_fulfilled
                    } else {
                        reaction.on_rejected
                    };
                    match handler {
                        Some(handler) if handler.is_callable() => {
                            match self.call_value(&handler, Value::Undefined, &[value]) {
                                Ok(result) => {
                                    let _ = self.resolve_promise(&reaction.result, result);
                                }
                                Err(error) => {
                                    self.reject_promise(&reaction.result, error.value);
                                }
                            }
                        }
                        _ => {
                            self.settle_promise(&reaction.result, fulfilled, value);
                        }
                    }
                }
                PromiseJob::Thenable {
                    promise,
                    thenable,
                    then_fn,
                } => {
                    let resolve_fn = self.make_resolver(&promise, false);
                    let reject_fn = self.make_resolver(&promise, true);
                    let result = self.call_value(
                        &then_fn,
                        thenable,
                        &[resolve_fn, reject_fn],
                    );
                    if let Err(error) = result {
                        self.reject_promise(&promise, error.value);
                    }
                }
                PromiseJob::ResumeAsync {
                    continuation,
                    fulfilled,
                    value,
                } => {
                    let slot = self.async_continuations.get_mut(continuation);
                    let cont = slot.and_then(|item| item.take());
                    if let Some(cont) = cont {
                        let base = self.frames.len();
                        let mut frame = cont.frame;
                        frame.stack_base = self.stack.len();
                        self.stack.extend(cont.stack);
                        if fulfilled {
                            self.stack.push(value);
                            self.frames.push(frame);
                        } else {
                            let ip = frame.ip.saturating_sub(1);
                            self.frames.push(frame);
                            match self.dispatch_exception(value, ip, base) {
                                Ok(()) => {}
                                Err(error) => {
                                    // The async frame already rejected its
                                    // promise; nothing else to propagate.
                                    let _ = error;
                                }
                            }
                        }
                        if !self.frames.is_empty() && self.frames.len() > base {
                            let _ = self.run_until(base);
                        }
                    }
                }
                PromiseJob::Finally {
                    callback,
                    result,
                    fulfilled,
                    value,
                } => {
                    if callback.is_callable() {
                        if let Err(error) = self.call_value(&callback, Value::Undefined, &[]) {
                            self.reject_promise(&result, error.value);
                            continue;
                        }
                    }
                    self.settle_promise(&result, fulfilled, value);
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------ promises

    pub fn new_promise(&self) -> ObjRef {
        Rc::new(RefCell::new(Object {
            proto: Some(self.builtins.promise_proto.clone()),
            props: Vec::new(),
            kind: ObjKind::Promise(PromiseData {
                state: PromiseState::Pending,
                reactions: Vec::new(),
                waiters: Vec::new(),
                finalizers: Vec::new(),
            }),
            extensible: true,
        }))
    }

    pub fn promise_state(promise: &ObjRef) -> PromiseState {
        let borrowed = promise.borrow();
        match &borrowed.kind {
            ObjKind::Promise(data) => data.state.clone(),
            _ => PromiseState::Pending,
        }
    }

    pub fn is_promise(value: &Value) -> bool {
        matches!(value, Value::Object(obj) if matches!(obj.borrow().kind, ObjKind::Promise(_)))
    }

    /// A native resolve/reject callback bound to `promise` through `bound_this`
    /// wrapper properties, used when adopting thenables and in `Promise.all`.
    fn make_resolver(&self, promise: &ObjRef, reject: bool) -> Value {
        let holder = self.new_object();
        holder
            .borrow_mut()
            .define_data("__promise__", Value::Object(promise.clone()));
        let obj = crate::builtins::native_object(
            self,
            if reject { "reject" } else { "resolve" },
            1,
            if reject {
                promise_reject_native
            } else {
                promise_resolve_native
            },
        );
        {
            let mut borrowed = obj.borrow_mut();
            if let ObjKind::Function(func) = &borrowed.kind {
                let mut updated = (**func).clone();
                updated.bound_this = Some(Value::Object(holder));
                borrowed.kind = ObjKind::Function(Rc::new(updated));
            }
        }
        Value::Object(obj)
    }

    /// Returns the native `(resolve, reject)` callbacks for a promise, used by
    /// the `Promise` constructor, `Promise.race` and friends.
    pub fn promise_capability(&self, promise: &ObjRef) -> (Value, Value) {
        (
            self.make_resolver(promise, false),
            self.make_resolver(promise, true),
        )
    }

    /// Resolves `promise` with `value`, adopting thenables asynchronously.
    pub fn resolve_promise(&mut self, promise: &ObjRef, value: Value) -> Result<(), JsError> {
        if !matches!(Self::promise_state(promise), PromiseState::Pending) {
            return Ok(());
        }
        if let Value::Object(obj) = &value {
            if Rc::ptr_eq(obj, promise) {
                let error = self.type_error("promise 不能以自身解决");
                self.reject_promise(promise, error.value);
                return Ok(());
            }
            if matches!(obj.borrow().kind, ObjKind::Promise(_)) {
                // Adopt another promise: mirror its settlement into ours.
                let resolve_fn = self.make_resolver(promise, false);
                let reject_fn = self.make_resolver(promise, true);
                let chained = self.new_promise();
                self.add_reaction(obj, Some(resolve_fn), Some(reject_fn), chained);
                return Ok(());
            }
            let then = match self.get_property(&value, "then") {
                Ok(then) => then,
                Err(error) => {
                    self.reject_promise(promise, error.value);
                    return Ok(());
                }
            };
            if then.is_callable() {
                self.pending_promise_jobs.push(PromiseJob::Thenable {
                    promise: promise.clone(),
                    thenable: value,
                    then_fn: then,
                });
                return Ok(());
            }
        }
        self.settle_promise(promise, true, value);
        Ok(())
    }

    pub fn reject_promise(&mut self, promise: &ObjRef, reason: Value) {
        self.settle_promise(promise, false, reason);
    }

    /// Transitions a pending promise to fulfilled or rejected and queues its
    /// reactions, finalizers and suspended `await` continuations as jobs.
    pub fn settle_promise(&mut self, promise: &ObjRef, fulfilled: bool, value: Value) {
        let (reactions, waiters, finalizers) = {
            let mut borrowed = promise.borrow_mut();
            match &mut borrowed.kind {
                ObjKind::Promise(data) => {
                    if !matches!(data.state, PromiseState::Pending) {
                        return;
                    }
                    data.state = if fulfilled {
                        PromiseState::Fulfilled(value.clone())
                    } else {
                        PromiseState::Rejected(value.clone())
                    };
                    (
                        core::mem::take(&mut data.reactions),
                        core::mem::take(&mut data.waiters),
                        core::mem::take(&mut data.finalizers),
                    )
                }
                _ => return,
            }
        };
        for reaction in reactions {
            self.pending_promise_jobs.push(PromiseJob::Reaction {
                reaction,
                fulfilled,
                value: value.clone(),
            });
        }
        for waiter in waiters {
            self.pending_promise_jobs.push(PromiseJob::ResumeAsync {
                continuation: waiter.continuation,
                fulfilled: fulfilled && !waiter.on_reject,
                value: value.clone(),
            });
        }
        for (callback, result) in finalizers {
            self.pending_promise_jobs.push(PromiseJob::Finally {
                callback,
                result,
                fulfilled,
                value: value.clone(),
            });
        }
    }

    /// Attaches a reaction to `promise`; runs as a microtask when settled.
    pub fn add_reaction(
        &mut self,
        promise: &ObjRef,
        on_fulfilled: Option<Value>,
        on_rejected: Option<Value>,
        result: ObjRef,
    ) {
        let settled = {
            let mut borrowed = promise.borrow_mut();
            match &mut borrowed.kind {
                ObjKind::Promise(data) => {
                    if matches!(data.state, PromiseState::Pending) {
                        data.reactions.push(PromiseReaction {
                            on_fulfilled,
                            on_rejected,
                            result,
                        });
                        return;
                    }
                    match &data.state {
                        PromiseState::Fulfilled(value) => Some((true, value.clone())),
                        PromiseState::Rejected(value) => Some((false, value.clone())),
                        PromiseState::Pending => None,
                    }
                }
                _ => None,
            }
        };
        if let Some((fulfilled, value)) = settled {
            self.pending_promise_jobs.push(PromiseJob::Reaction {
                reaction: PromiseReaction {
                    on_fulfilled,
                    on_rejected,
                    result,
                },
                fulfilled,
                value,
            });
        }
    }

    /// Registers a `finally` callback; it runs after settlement and its result
    /// promise settles with the original outcome.
    pub fn add_finalizer(&mut self, promise: &ObjRef, callback: Value, result: ObjRef) {
        let settled = {
            let mut borrowed = promise.borrow_mut();
            match &mut borrowed.kind {
                ObjKind::Promise(data) => {
                    if matches!(data.state, PromiseState::Pending) {
                        data.finalizers.push((callback, result));
                        return;
                    }
                    match &data.state {
                        PromiseState::Fulfilled(value) => Some((true, value.clone())),
                        PromiseState::Rejected(value) => Some((false, value.clone())),
                        PromiseState::Pending => None,
                    }
                }
                _ => None,
            }
        };
        if let Some((fulfilled, value)) = settled {
            self.pending_promise_jobs.push(PromiseJob::Finally {
                callback,
                result,
                fulfilled,
                value,
            });
        }
    }

    /// Registers an `await` continuation on a pending promise.
    pub fn add_waiter(&mut self, promise: &ObjRef, continuation: usize, on_reject: bool) {
        if let ObjKind::Promise(data) = &mut promise.borrow_mut().kind {
            data.waiters.push(PromiseWaiter {
                continuation,
                on_reject,
            });
        }
    }

    // ---------------------------------------------------------------- generators

    fn iterator_result(&self, value: Value, done: bool) -> Value {
        let obj = Rc::new(RefCell::new(Object::new(Some(
            self.builtins.object_proto.clone(),
        ))));
        {
            let mut borrowed = obj.borrow_mut();
            borrowed.define_data("value", value);
            borrowed.define_data("done", Value::Bool(done));
        }
        Value::Object(obj)
    }

    /// Advances a generator: `mode` 0 = next, 1 = return, 2 = throw.
    pub fn generator_step(
        &mut self,
        generator: &Value,
        mode: u8,
        arg: Value,
    ) -> Result<Value, JsError> {
        let obj = match generator {
            Value::Object(obj) => obj.clone(),
            _ => return Err(self.type_error("不是生成器对象")),
        };
        let mut taken = None;
        let mut was_started = false;
        let mut done = false;
        {
            let mut borrowed = obj.borrow_mut();
            match &mut borrowed.kind {
                ObjKind::Generator(state) => {
                    if state.done {
                        done = true;
                    } else {
                        was_started = state.started;
                        state.started = true;
                        taken = state.suspended.take();
                    }
                }
                _ => return Err(self.type_error("不是生成器对象")),
            }
        }
        if done {
            if mode == 2 {
                return Err(JsError::new(arg));
            }
            return Ok(self.iterator_result(
                if mode == 1 { arg } else { Value::Undefined },
                true,
            ));
        }
        let Some((mut frame, saved)) = taken else {
            return Ok(self.iterator_result(Value::Undefined, true));
        };
        let base = self.frames.len();
        frame.stack_base = self.stack.len();
        self.stack.extend(saved);
        if mode == 0 {
            if was_started {
                self.stack.push(arg.clone());
            }
        }
        self.frames.push(frame);
        self.generator_yielded = false;
        match mode {
            1 => {
                let frame_index = self.frames.len() - 1;
                self.complete(frame_index, Completion::Return(arg), 0, base)?;
            }
            2 => {
                let ip = self
                    .frames
                    .last()
                    .map(|frame| frame.ip.saturating_sub(1))
                    .unwrap_or(0);
                self.dispatch_exception(arg, ip, base)?;
            }
            _ => {}
        }
        let outcome = self.run_until(base);
        match outcome {
            Ok(value) => {
                if self.generator_yielded {
                    Ok(self.iterator_result(value, false))
                } else {
                    self.mark_generator_done(&obj);
                    Ok(self.iterator_result(value, true))
                }
            }
            Err(error) => {
                self.mark_generator_done(&obj);
                Err(error)
            }
        }
    }

    fn mark_generator_done(&self, obj: &ObjRef) {
        if let ObjKind::Generator(state) = &mut obj.borrow_mut().kind {
            state.done = true;
            state.suspended = None;
        }
    }

    /// Tears the realm down: walks every object and environment reachable from
    /// the globals, prototypes, stack, frames and suspended continuations, then
    /// clears their slots. This breaks all cycles rooted in the realm (globals,
    /// prototypes, closures, DOM handles) so they are freed on drop instead of
    /// waiting for process exit.
    pub fn teardown(&mut self) {
        let mut pending_objects: Vec<ObjRef> = Vec::new();
        let mut pending_envs: Vec<EnvRef> = vec![self.globals_ref()];
        pending_objects.push(self.global_obj.clone());
        for proto in [
            &self.builtins.object_proto,
            &self.builtins.function_proto,
            &self.builtins.array_proto,
            &self.builtins.string_proto,
            &self.builtins.number_proto,
            &self.builtins.boolean_proto,
            &self.builtins.error_proto,
            &self.builtins.type_error_proto,
            &self.builtins.range_error_proto,
            &self.builtins.reference_error_proto,
            &self.builtins.syntax_error_proto,
            &self.builtins.map_proto,
            &self.builtins.set_proto,
            &self.builtins.date_proto,
            &self.builtins.regexp_proto,
            &self.builtins.iterator_proto,
            &self.builtins.promise_proto,
            &self.builtins.generator_proto,
            &self.builtins.symbol_proto,
        ] {
            pending_objects.push(proto.clone());
        }
        let stack = core::mem::take(&mut self.stack);
        for value in &stack {
            if let Value::Object(obj) = value {
                pending_objects.push(obj.clone());
            }
        }
        let frames = core::mem::take(&mut self.frames);
        for frame in &frames {
            self.trace_frame(frame, &mut pending_objects, &mut pending_envs);
        }
        let continuations = core::mem::take(&mut self.async_continuations);
        for continuation in continuations.into_iter().flatten() {
            self.trace_frame(&continuation.frame, &mut pending_objects, &mut pending_envs);
            for value in &continuation.stack {
                if let Value::Object(obj) = value {
                    pending_objects.push(obj.clone());
                }
            }
        }
        let jobs = core::mem::take(&mut self.pending_promise_jobs);
        for job in &jobs {
            match job {
                PromiseJob::Reaction { reaction, value, .. } => {
                    pending_objects.push(reaction.result.clone());
                    if let Some(handler) = &reaction.on_fulfilled {
                        if let Value::Object(obj) = handler {
                            pending_objects.push(obj.clone());
                        }
                    }
                    if let Some(handler) = &reaction.on_rejected {
                        if let Value::Object(obj) = handler {
                            pending_objects.push(obj.clone());
                        }
                    }
                    if let Value::Object(obj) = value {
                        pending_objects.push(obj.clone());
                    }
                }
                PromiseJob::Thenable {
                    promise,
                    thenable,
                    then_fn,
                } => {
                    pending_objects.push(promise.clone());
                    if let Value::Object(obj) = thenable {
                        pending_objects.push(obj.clone());
                    }
                    if let Value::Object(obj) = then_fn {
                        pending_objects.push(obj.clone());
                    }
                }
                PromiseJob::ResumeAsync { value, .. } => {
                    if let Value::Object(obj) = value {
                        pending_objects.push(obj.clone());
                    }
                }
                PromiseJob::Finally {
                    callback,
                    result,
                    value,
                    ..
                } => {
                    pending_objects.push(result.clone());
                    for value in [callback, value] {
                        if let Value::Object(obj) = value {
                            pending_objects.push(obj.clone());
                        }
                    }
                }
            }
        }

        let mut seen_objects: Vec<usize> = Vec::new();
        let mut seen_envs: Vec<usize> = Vec::new();
        let mut objects: Vec<ObjRef> = Vec::new();
        let mut envs: Vec<EnvRef> = Vec::new();
        loop {
            while let Some(env) = pending_envs.pop() {
                let pointer = Rc::as_ptr(&env) as usize;
                if seen_envs.contains(&pointer) {
                    continue;
                }
                seen_envs.push(pointer);
                {
                    let borrowed = env.borrow();
                    if let Some(parent) = &borrowed.parent {
                        pending_envs.push(parent.clone());
                    }
                    for (_, value) in &borrowed.vars {
                        if let Value::Object(obj) = value {
                            pending_objects.push(obj.clone());
                        }
                    }
                    if let Some(this) = &borrowed.this_binding {
                        if let Value::Object(obj) = this {
                            pending_objects.push(obj.clone());
                        }
                    }
                }
                envs.push(env);
            }
            let Some(obj) = pending_objects.pop() else {
                break;
            };
            let pointer = Rc::as_ptr(&obj) as usize;
            if seen_objects.contains(&pointer) {
                continue;
            }
            seen_objects.push(pointer);
            {
                let borrowed = obj.borrow();
                if let Some(proto) = &borrowed.proto {
                    pending_objects.push(proto.clone());
                }
                for prop in &borrowed.props {
                    for value in [Some(&prop.value), prop.get.as_ref(), prop.set.as_ref()]
                        .into_iter()
                        .flatten()
                    {
                        if let Value::Object(child) = value {
                            pending_objects.push(child.clone());
                        }
                    }
                }
                match &borrowed.kind {
                    ObjKind::Array(values)
                    | ObjKind::Arguments(values)
                    | ObjKind::Set(values) => {
                        for value in values {
                            if let Value::Object(child) = value {
                                pending_objects.push(child.clone());
                            }
                        }
                    }
                    ObjKind::Map(entries) => {
                        for (key, value) in entries {
                            for item in [key, value] {
                                if let Value::Object(child) = item {
                                    pending_objects.push(child.clone());
                                }
                            }
                        }
                    }
                    ObjKind::Function(func) => {
                        if let Some(env) = &func.closure {
                            pending_envs.push(env.clone());
                        }
                        if let Some(home) = &func.home {
                            pending_objects.push(home.clone());
                        }
                        for value in func
                            .bound_args
                            .iter()
                            .chain(func.bound_this.iter())
                            .chain(func.bound_target.iter())
                        {
                            if let Value::Object(child) = value {
                                pending_objects.push(child.clone());
                            }
                        }
                    }
                    ObjKind::Boxed(inner) => {
                        if let Value::Object(child) = inner {
                            pending_objects.push(child.clone());
                        }
                    }
                    ObjKind::Iterator(state) => match state {
                        IteratorState::Indexed { values, .. } => {
                            for value in values {
                                if let Value::Object(child) = value {
                                    pending_objects.push(child.clone());
                                }
                            }
                        }
                        IteratorState::Entries { pairs, .. } => {
                            for (key, value) in pairs {
                                for item in [key, value] {
                                    if let Value::Object(child) = item {
                                        pending_objects.push(child.clone());
                                    }
                                }
                            }
                        }
                        IteratorState::Range { .. } => {}
                    },
                    ObjKind::Promise(data) => {
                        match &data.state {
                            PromiseState::Fulfilled(value) | PromiseState::Rejected(value) => {
                                if let Value::Object(child) = value {
                                    pending_objects.push(child.clone());
                                }
                            }
                            PromiseState::Pending => {}
                        }
                        for reaction in &data.reactions {
                            pending_objects.push(reaction.result.clone());
                            for handler in [&reaction.on_fulfilled, &reaction.on_rejected]
                                .into_iter()
                                .flatten()
                            {
                                if let Value::Object(child) = handler {
                                    pending_objects.push(child.clone());
                                }
                            }
                        }
                        for (callback, result) in &data.finalizers {
                            pending_objects.push(result.clone());
                            if let Value::Object(child) = callback {
                                pending_objects.push(child.clone());
                            }
                        }
                    }
                    ObjKind::Generator(state) => {
                        if let Some((frame, values)) = &state.suspended {
                            self.trace_frame(frame, &mut pending_objects, &mut pending_envs);
                            for value in values {
                                if let Value::Object(child) = value {
                                    pending_objects.push(child.clone());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            objects.push(obj);
        }

        for env in envs {
            let mut borrowed = env.borrow_mut();
            borrowed.vars.clear();
            borrowed.parent = None;
            borrowed.this_binding = None;
        }
        for obj in objects {
            let mut borrowed = obj.borrow_mut();
            borrowed.props.clear();
            borrowed.proto = None;
            borrowed.kind = ObjKind::Ordinary;
            borrowed.extensible = false;
        }
        self.pending_promise_jobs.clear();
        self.async_continuations.clear();
    }

    fn globals_ref(&self) -> EnvRef {
        self.globals.clone()
    }

    fn trace_frame(
        &self,
        frame: &Frame,
        objects: &mut Vec<ObjRef>,
        envs: &mut Vec<EnvRef>,
    ) {
        envs.push(frame.env.clone());
        for handler in &frame.handlers {
            envs.push(handler.env.clone());
        }
        if let Some(func) = &frame.func {
            if let Some(env) = &func.closure {
                envs.push(env.clone());
            }
        }
        for value in frame
            .args
            .iter()
            .chain(frame.construct_this.iter())
        {
            if let Value::Object(obj) = value {
                objects.push(obj.clone());
            }
        }
        if let Some(promise) = &frame.async_promise {
            objects.push(promise.clone());
        }
        if let Some(generator) = &frame.generator {
            objects.push(generator.clone());
        }
        for pending in &frame.pending {
            match &pending.kind {
                Completion::Throw(value) | Completion::Return(value) => {
                    if let Value::Object(obj) = value {
                        objects.push(obj.clone());
                    }
                }
                Completion::Jump(_) => {}
            }
        }
    }
}

fn promise_resolve_native(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Value::Object(holder) = this {
        let promise = holder
            .borrow()
            .get_own("__promise__")
            .and_then(|prop| prop.value.as_object());
        if let Some(promise) = promise {
            let value = args.first().cloned().unwrap_or(Value::Undefined);
            vm.resolve_promise(&promise, value)?;
        }
    }
    Ok(Value::Undefined)
}

fn promise_reject_native(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Value::Object(holder) = this {
        let promise = holder
            .borrow()
            .get_own("__promise__")
            .and_then(|prop| prop.value.as_object());
        if let Some(promise) = promise {
            let value = args.first().cloned().unwrap_or(Value::Undefined);
            vm.reject_promise(&promise, value);
        }
    }
    Ok(Value::Undefined)
}

impl Vm {
    fn push(&mut self, value: Value) {
        self.stack.push(value);
    }

    fn pop(&mut self) -> Value {
        self.stack.pop().unwrap_or(Value::Undefined)
    }

    fn pop_args(&mut self, count: u32) -> Vec<Value> {
        let count = count as usize;
        if count == 0 {
            return Vec::new();
        }
        let start = self.stack.len().saturating_sub(count);
        self.stack.split_off(start)
    }

    fn const_str(&self, index: u32) -> String {
        let frame = self.frames.last().expect("frame");
        match &frame.chunk.constants[index as usize] {
            Constant::Str(text) => text.clone(),
            Constant::Number(number) => numfmt::number_to_string(*number),
            Constant::Func(_) => String::new(),
        }
    }

    fn const_template(&self, index: u32) -> Rc<FuncTemplate> {
        let frame = self.frames.last().expect("frame");
        match &frame.chunk.constants[index as usize] {
            Constant::Func(template) => template.clone(),
            _ => panic!("constant is not a function template"),
        }
    }

    fn current_env(&self) -> EnvRef {
        self.frames.last().expect("frame").env.clone()
    }

    fn run_until(&mut self, base_depth: usize) -> Result<Value, JsError> {
        loop {
            if self.frames.len() <= base_depth {
                return Ok(self.stack.pop().unwrap_or(Value::Undefined));
            }
            self.step_count = self.step_count.wrapping_add(1);
            if self.step_count > self.step_limit {
                self.step_count = 0;
                let error = self.range_error("脚本执行超时");
                let ip = self
                    .frames
                    .last()
                    .map(|frame| frame.ip.saturating_sub(1))
                    .unwrap_or(0);
                match self.dispatch_exception(error.value, ip, base_depth) {
                    Ok(()) => continue,
                    Err(error) => return Err(error),
                }
            }
            let (op, ip) = {
                let frame = self.frames.last_mut().unwrap();
                let ip = frame.ip;
                if ip >= frame.chunk.code.len() {
                    (None, ip)
                } else {
                    frame.ip += 1;
                    (Some(frame.chunk.code[ip].clone()), ip)
                }
            };
            let Some(op) = op else {
                let frame_index = self.frames.len() - 1;
                self.complete(frame_index, Completion::Return(Value::Undefined), ip, base_depth)?;
                continue;
            };
            if let Err(error) = self.exec_op(&op, ip, base_depth) {
                match self.dispatch_exception(error.value, ip, base_depth) {
                    Ok(()) => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }

    fn dispatch_exception(
        &mut self,
        value: Value,
        ip: usize,
        base_depth: usize,
    ) -> Result<(), JsError> {
        let mut at_ip = ip;
        loop {
            if self.frames.len() <= base_depth {
                return Err(JsError::new(value));
            }
            let frame_index = self.frames.len() - 1;
            let found = {
                let frame = &self.frames[frame_index];
                let mut found = None;
                for index in (0..frame.handlers.len()).rev() {
                    let handler = &frame.handlers[index];
                    if at_ip as u32 >= handler.start && (at_ip as u32) < handler.end {
                        found = Some(index);
                        break;
                    }
                }
                found
            };
            if let Some(handler_index) = found {
                let (catch, catch_end, finally, stack_len, env) = {
                    let frame = &self.frames[frame_index];
                    let handler = &frame.handlers[handler_index];
                    (
                        handler.catch,
                        handler.catch_end,
                        handler.finally,
                        handler.stack_len,
                        handler.env.clone(),
                    )
                };
                if catch != NO_TARGET {
                    {
                        let frame = &mut self.frames[frame_index];
                        if finally != NO_TARGET {
                            let handler = &mut frame.handlers[handler_index];
                            handler.start = catch;
                            handler.end = catch_end;
                            handler.catch = NO_TARGET;
                            handler.catch_end = NO_TARGET;
                            handler.stack_len = stack_len;
                            handler.env = env.clone();
                        } else {
                            frame.handlers.remove(handler_index);
                        }
                        frame.ip = catch as usize;
                        frame.env = env;
                    }
                    self.stack.truncate(stack_len);
                    self.stack.push(value);
                    return Ok(());
                }
                if finally != NO_TARGET {
                    {
                        let frame = &mut self.frames[frame_index];
                        frame.handlers.remove(handler_index);
                        frame.pending.push(Pending {
                            kind: Completion::Throw(value.clone()),
                            ip: at_ip,
                        });
                        frame.ip = finally as usize;
                        frame.env = env;
                    }
                    self.stack.truncate(stack_len);
                    return Ok(());
                }
                self.frames[frame_index].handlers.remove(handler_index);
                continue;
            }
            // No handler in this frame: drop it and look in the caller.
            let frame = self.frames.pop().unwrap();
            self.stack.truncate(frame.stack_base);
            if let Some(promise) = &frame.async_promise {
                // An uncaught throw inside an async function rejects its promise
                // instead of unwinding into the caller.
                self.reject_promise(promise, value.clone());
                self.stack.push(Value::Object(promise.clone()));
                // The caller receives the rejected promise as a normal result
                // and keeps executing; the throw does not unwind past it.
                return Ok(());
            }
            if self.frames.len() <= base_depth {
                return Err(JsError::new(value));
            }
            at_ip = self.frames.last().unwrap().ip.saturating_sub(1);
        }
    }

    fn complete(
        &mut self,
        frame_index: usize,
        kind: Completion,
        ip: usize,
        base_depth: usize,
    ) -> Result<(), JsError> {
        let kind = kind;
        loop {
            if frame_index >= self.frames.len() {
                return Ok(());
            }
            let mut found: Option<usize> = None;
            {
                let frame = &self.frames[frame_index];
                for index in (0..frame.handlers.len()).rev() {
                    let handler = &frame.handlers[index];
                    if ip as u32 >= handler.start && (ip as u32) < handler.end {
                        if let Completion::Jump(target) = &kind {
                            if *target >= handler.start && *target < handler.end {
                                self.frames[frame_index].ip = *target as usize;
                                return Ok(());
                            }
                        }
                        found = Some(index);
                        break;
                    }
                }
            }
            if let Some(handler_index) = found {
                let (finally, stack_len, env) = {
                    let handler = &self.frames[frame_index].handlers[handler_index];
                    (handler.finally, handler.stack_len, handler.env.clone())
                };
                if finally != NO_TARGET {
                    {
                        let frame = &mut self.frames[frame_index];
                        frame.handlers.remove(handler_index);
                        frame.pending.push(Pending {
                            kind: kind.clone(),
                            ip,
                        });
                        frame.ip = finally as usize;
                        frame.env = env;
                    }
                    self.stack.truncate(stack_len);
                    return Ok(());
                }
                self.frames[frame_index].handlers.remove(handler_index);
                continue;
            }
            match kind {
                Completion::Jump(target) => {
                    self.frames[frame_index].ip = target as usize;
                    return Ok(());
                }
                Completion::Return(mut value) => {
                    let frame = self.frames.pop().unwrap();
                    if let Some(this_obj) = frame.construct_this {
                        if !matches!(value, Value::Object(_)) {
                            value = this_obj;
                        }
                    }
                    if let Some(promise) = &frame.async_promise {
                        if let Err(error) = self.resolve_promise(promise, value) {
                            self.reject_promise(promise, error.value);
                        }
                        self.stack.truncate(frame.stack_base);
                        self.stack.push(Value::Object(promise.clone()));
                        return Ok(());
                    }
                    self.stack.truncate(frame.stack_base);
                    self.stack.push(value);
                    let _ = base_depth;
                    return Ok(());
                }
                Completion::Throw(value) => {
                    return self.dispatch_exception(value, ip, base_depth);
                }
            }
        }
    }

    fn exec_op(&mut self, op: &Op, ip: usize, base_depth: usize) -> Result<(), JsError> {
        match op {
            Op::Const(index) => {
                let value = {
                    let frame = self.frames.last().unwrap();
                    match &frame.chunk.constants[*index as usize] {
                        Constant::Number(number) => Value::Number(*number),
                        Constant::Str(text) => Value::str(text.as_str()),
                        Constant::Func(_) => {
                            // A bare function constant only appears via Closure.
                            return Err(self.type_error("内部错误：函数常量被直接加载"));
                        }
                    }
                };
                self.push(value);
            }
            Op::Undefined => self.push(Value::Undefined),
            Op::Null => self.push(Value::Null),
            Op::True => self.push(Value::Bool(true)),
            Op::False => self.push(Value::Bool(false)),
            Op::Hole => self.push(Value::Hole),
            Op::Pop => {
                self.pop();
            }
            Op::Dup => {
                let value = self.stack.last().cloned().unwrap_or(Value::Undefined);
                self.push(value);
            }
            Op::Dup2 => {
                let len = self.stack.len();
                let a = self
                    .stack
                    .get(len.wrapping_sub(2))
                    .cloned()
                    .unwrap_or(Value::Undefined);
                let b = self
                    .stack
                    .get(len.wrapping_sub(1))
                    .cloned()
                    .unwrap_or(Value::Undefined);
                self.push(a);
                self.push(b);
            }
            Op::Swap => {
                let len = self.stack.len();
                if len >= 2 {
                    self.stack.swap(len - 1, len - 2);
                }
            }
            Op::Nip => {
                let top = self.pop();
                self.pop();
                self.push(top);
            }
            Op::GetVar(index) => {
                let name = self.const_str(*index);
                if let Some(value) = Env::lookup(&self.current_env(), &name) {
                    self.push(value);
                } else {
                    let from_global = self
                        .global_obj
                        .borrow()
                        .get_own(&name)
                        .map(|prop| prop.value.clone());
                    match from_global {
                        Some(value) => self.push(value),
                        None => return Err(self.reference_error(&format!("{name} 未定义"))),
                    }
                }
            }
            Op::SetVar(index) => {
                let name = self.const_str(*index);
                let value = self.stack.last().cloned().unwrap_or(Value::Undefined);
                let env = self.current_env();
                if !Env::assign(&env, &name, &value) {
                    if !Env::assign(&self.globals.clone(), &name, &value) {
                        Env::declare(&self.globals.clone(), &name, value.clone());
                    }
                    self.global_obj.borrow_mut().define_data(&name, value);
                } else if Rc::ptr_eq(&env, &self.globals) {
                    self.global_obj.borrow_mut().define_data(&name, self.stack.last().cloned().unwrap_or(Value::Undefined));
                }
            }
            Op::InitVar(index) => {
                let name = self.const_str(*index);
                let value = self.stack.last().cloned().unwrap_or(Value::Undefined);
                let env = self.current_env();
                Env::declare(&env, &name, value.clone());
                if Rc::ptr_eq(&env, &self.globals) {
                    self.global_obj.borrow_mut().define_data(&name, value);
                }
            }
            Op::DeclareVar(index) => {
                let name = self.const_str(*index);
                let env = self.current_env();
                Env::declare_if_absent(&env, &name, Value::Undefined);
                if Rc::ptr_eq(&env, &self.globals) {
                    let mut global = self.global_obj.borrow_mut();
                    if global.get_own(&name).is_none() {
                        global.define_data(&name, Value::Undefined);
                    }
                }
            }
            Op::DeleteVar(index) => {
                let name = self.const_str(*index);
                let exists = Env::lookup(&self.current_env(), &name).is_some();
                if exists {
                    self.push(Value::Bool(false));
                } else {
                    let removed = self.global_obj.borrow_mut().remove(&name);
                    self.push(Value::Bool(removed || true));
                }
            }
            Op::TypeOfVar(index) => {
                let name = self.const_str(*index);
                let value = Env::lookup(&self.current_env(), &name).or_else(|| {
                    self.global_obj
                        .borrow()
                        .get_own(&name)
                        .map(|prop| prop.value.clone())
                });
                let tag = value.map(|v| v.type_of()).unwrap_or("undefined");
                self.push(Value::str(tag));
            }
            Op::TypeOf => {
                let value = self.pop();
                let tag = value.type_of();
                self.push(Value::str(tag));
            }
            Op::This => {
                let value = Env::this_value(&self.current_env());
                self.push(value);
            }
            Op::PushEnv => {
                let parent = self.current_env();
                let env = Env::new(Some(parent));
                self.frames.last_mut().unwrap().env = env;
            }
            Op::PopEnv => {
                let frame = self.frames.last_mut().unwrap();
                let parent = frame.env.borrow().parent.clone();
                if let Some(parent) = parent {
                    frame.env = parent;
                }
            }
            Op::RefreshEnv => {
                let frame = self.frames.last_mut().unwrap();
                let (parent, vars, this_binding) = {
                    let borrowed = frame.env.borrow();
                    (
                        borrowed.parent.clone(),
                        borrowed.vars.clone(),
                        borrowed.this_binding.clone(),
                    )
                };
                frame.env = Rc::new(RefCell::new(Env {
                    parent,
                    vars,
                    this_binding,
                }));
            }
            Op::Jump(target) => {
                self.frames.last_mut().unwrap().ip = *target as usize;
            }
            Op::JumpIfFalse(target) => {
                let value = self.pop();
                if !value.truthy() {
                    self.frames.last_mut().unwrap().ip = *target as usize;
                }
            }
            Op::JumpIfTrue(target) => {
                let value = self.pop();
                if value.truthy() {
                    self.frames.last_mut().unwrap().ip = *target as usize;
                }
            }
            Op::JumpIfNotUndefined(target) => {
                let value = self.pop();
                if !matches!(value, Value::Undefined | Value::Hole) {
                    self.frames.last_mut().unwrap().ip = *target as usize;
                }
            }
            Op::JumpIfNullish(target) => {
                let value = self.pop();
                if value.is_nullish() {
                    self.frames.last_mut().unwrap().ip = *target as usize;
                }
            }
            Op::JumpIfNotNullish(target) => {
                let value = self.pop();
                if !value.is_nullish() {
                    self.frames.last_mut().unwrap().ip = *target as usize;
                }
            }
            Op::OptChainJump(target) => {
                let nullish = self.stack.last().map(|value| value.is_nullish()).unwrap_or(false);
                if nullish {
                    self.pop();
                    self.push(Value::Undefined);
                    self.frames.last_mut().unwrap().ip = *target as usize;
                }
            }
            Op::OptCallJump(target) => {
                let nullish = self.stack.last().map(|value| value.is_nullish()).unwrap_or(false);
                if nullish {
                    self.pop();
                    self.pop();
                    self.push(Value::Undefined);
                    self.frames.last_mut().unwrap().ip = *target as usize;
                }
            }
            Op::Return => {
                let value = self.pop();
                let frame_index = self.frames.len() - 1;
                self.complete(frame_index, Completion::Return(value), ip, base_depth)?;
            }
            Op::Yield => {
                let value = self.pop();
                let frame = self.frames.pop().unwrap();
                let saved = self.stack.split_off(frame.stack_base);
                let generator = frame.generator.clone();
                if let Some(generator) = generator {
                    if let Ok(mut borrowed) = generator.try_borrow_mut() {
                        if let ObjKind::Generator(state) = &mut borrowed.kind {
                            state.suspended = Some((frame, saved));
                        }
                    }
                }
                self.generator_yielded = true;
                self.stack.push(value);
            }
            Op::YieldStar => {
                let active = self.frames.last().and_then(|frame| frame.yield_star.clone());
                let iterator = if let Some(iterator) = active {
                    // Resumed: discard the value sent by next() and advance.
                    let _ = self.pop();
                    iterator
                } else {
                    let iterable = self.pop();
                    let iterator = match self.make_iterator(&iterable) {
                        Ok(iterator) => iterator,
                        Err(error) => {
                            self.dispatch_exception(error.value, ip, base_depth)?;
                            return Ok(());
                        }
                    };
                    if let Some(frame) = self.frames.last_mut() {
                        frame.yield_star = Some(iterator.clone());
                    }
                    iterator
                };
                let next = self.get_property(&iterator, "next")?;
                let step = self.call_value(&next, iterator.clone(), &[])?;
                let done = self.get_property(&step, "done")?.truthy();
                if done {
                    if let Some(frame) = self.frames.last_mut() {
                        frame.yield_star = None;
                    }
                    let value = self.get_property(&step, "value")?;
                    self.push(value);
                } else {
                    let value = self.get_property(&step, "value")?;
                    let mut frame = self.frames.pop().unwrap();
                    frame.ip = ip;
                    let saved = self.stack.split_off(frame.stack_base);
                    let generator = frame.generator.clone();
                    if let Some(generator) = generator {
                        if let Ok(mut borrowed) = generator.try_borrow_mut() {
                            if let ObjKind::Generator(state) = &mut borrowed.kind {
                                state.suspended = Some((frame, saved));
                            }
                        }
                    }
                    self.generator_yielded = true;
                    self.stack.push(value);
                }
            }
            Op::Await => {
                let value = self.pop();
                let promise = if let Value::Object(obj) = &value {
                    let is_promise = matches!(obj.borrow().kind, ObjKind::Promise(_));
                    if is_promise {
                        Some(obj.clone())
                    } else {
                        let then = self.get_property(&value, "then")?;
                        if then.is_callable() {
                            let promise = self.new_promise();
                            self.resolve_promise(&promise, value.clone())?;
                            Some(promise)
                        } else {
                            None
                        }
                    }
                } else {
                    None
                };
                let Some(promise) = promise else {
                    self.push(value);
                    return Ok(());
                };
                let mut state = Self::promise_state(&promise);
                if matches!(state, PromiseState::Pending) {
                    self.drain_jobs()?;
                    state = Self::promise_state(&promise);
                }
                match state {
                    PromiseState::Fulfilled(value) => self.push(value),
                    PromiseState::Rejected(reason) => {
                        self.dispatch_exception(reason, ip, base_depth)?;
                    }
                    PromiseState::Pending => {
                        let can_suspend = self
                            .frames
                            .last()
                            .map(|frame| frame.async_promise.is_some())
                            .unwrap_or(false);
                        if can_suspend {
                            let frame = self.frames.pop().unwrap();
                            let saved = self.stack.split_off(frame.stack_base);
                            let continuation = self.async_continuations.len();
                            let async_promise = frame.async_promise.clone().unwrap();
                            self.async_continuations.push(Some(AsyncContinuation {
                                frame,
                                stack: saved,
                            }));
                            self.add_waiter(&promise, continuation, false);
                            self.stack.push(Value::Object(async_promise));
                        } else {
                            self.push(Value::Undefined);
                        }
                    }
                }
            }
            Op::JumpAbrupt(target) => {
                let frame_index = self.frames.len() - 1;
                self.complete(frame_index, Completion::Jump(*target), ip, base_depth)?;
            }
            Op::Throw => {
                let value = self.pop();
                self.dispatch_exception(value, ip, base_depth)?;
            }
            Op::TryBegin {
                catch,
                catch_end,
                finally,
                end,
            } => {
                let frame = self.frames.last_mut().unwrap();
                let start = frame.ip as u32;
                let handler = Handler {
                    start,
                    end: *end,
                    catch: *catch,
                    catch_end: *catch_end,
                    finally: *finally,
                    stack_len: self.stack.len(),
                    env: frame.env.clone(),
                };
                frame.handlers.push(handler);
            }
            Op::TryEnd => {
                self.frames.last_mut().unwrap().handlers.pop();
            }
            Op::FinallyEnd => {
                let pending = self
                    .frames
                    .last_mut()
                    .and_then(|frame| frame.pending.pop());
                if let Some(pending) = pending {
                    match pending.kind {
                        Completion::Throw(value) => {
                            self.dispatch_exception(value, pending.ip, base_depth)?;
                        }
                        Completion::Return(value) => {
                            let frame_index = self.frames.len() - 1;
                            self.complete(
                                frame_index,
                                Completion::Return(value),
                                pending.ip,
                                base_depth,
                            )?;
                        }
                        Completion::Jump(target) => {
                            let frame_index = self.frames.len() - 1;
                            self.complete(
                                frame_index,
                                Completion::Jump(target),
                                pending.ip,
                                base_depth,
                            )?;
                        }
                    }
                }
            }
            _ => self.exec_op_rest(op, ip, base_depth)?,
        }
        Ok(())
    }

    fn exec_op_rest(&mut self, op: &Op, _ip: usize, _base_depth: usize) -> Result<(), JsError> {
        match op {
            Op::GetProp(index) => {
                let name = self.const_str(*index);
                let target = self.pop();
                let value = self.get_property(&target, &name)?;
                self.push(value);
            }
            Op::SetProp(index) => {
                let name = self.const_str(*index);
                let value = self.pop();
                let target = self.pop();
                self.set_property(&target, &name, value.clone())?;
                self.push(value);
            }
            Op::GetElem => {
                let key = self.pop();
                let target = self.pop();
                let value = self.get_element(&target, &key)?;
                self.push(value);
            }
            Op::SetElem => {
                let value = self.pop();
                let key = self.pop();
                let target = self.pop();
                self.set_element(&target, &key, value.clone())?;
                self.push(value);
            }
            Op::DeleteProp(index) => {
                let name = self.const_str(*index);
                let target = self.pop();
                let result = self.delete_property(&target, &name)?;
                self.push(Value::Bool(result));
            }
            Op::DeleteElem => {
                let key = self.pop();
                let target = self.pop();
                let name = self.to_property_key(&key)?;
                let result = self.delete_property(&target, &name)?;
                self.push(Value::Bool(result));
            }
            Op::Add => {
                let right = self.pop();
                let left = self.pop();
                let left_primitive = self.to_primitive(&left, "default")?;
                let right_primitive = self.to_primitive(&right, "default")?;
                if matches!(left_primitive, Value::Str(_)) || matches!(right_primitive, Value::Str(_)) {
                    let left_text = self.to_string(&left_primitive)?;
                    let right_text = self.to_string(&right_primitive)?;
                    self.push(Value::from_string(format!("{left_text}{right_text}")));
                } else {
                    let a = self.to_number(&left_primitive)?;
                    let b = self.to_number(&right_primitive)?;
                    self.push(Value::Number(a + b));
                }
            }
            Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Pow => {
                let right = self.pop();
                let left = self.pop();
                let a = self.to_number(&left)?;
                let b = self.to_number(&right)?;
                let result = match op {
                    Op::Sub => a - b,
                    Op::Mul => a * b,
                    Op::Div => a / b,
                    Op::Mod => a % b,
                    _ => js_pow(a, b),
                };
                self.push(Value::Number(result));
            }
            Op::Neg => {
                let value = self.pop();
                let number = self.to_number(&value)?;
                self.push(Value::Number(-number));
            }
            Op::Pos => {
                let value = self.pop();
                let number = self.to_number(&value)?;
                self.push(Value::Number(number));
            }
            Op::Not => {
                let value = self.pop();
                self.push(Value::Bool(!value.truthy()));
            }
            Op::BitNot => {
                let value = self.pop();
                let number = self.to_int32(&value)?;
                self.push(Value::Number((!number) as f64));
            }
            Op::Eq | Op::Neq => {
                let right = self.pop();
                let left = self.pop();
                let equal = self.loose_equals(&left, &right)?;
                self.push(Value::Bool(if matches!(op, Op::Eq) { equal } else { !equal }));
            }
            Op::StrictEq | Op::StrictNeq => {
                let right = self.pop();
                let left = self.pop();
                let equal = left.strict_eq(&right);
                self.push(Value::Bool(if matches!(op, Op::StrictEq) { equal } else { !equal }));
            }
            Op::Lt | Op::Gt | Op::Le | Op::Ge => {
                let right = self.pop();
                let left = self.pop();
                let result = self.relational(&left, &right, op)?;
                self.push(Value::Bool(result));
            }
            Op::In => {
                let target = self.pop();
                let key = self.pop();
                let name = self.to_property_key(&key)?;
                let obj = match target {
                    Value::Object(obj) => obj,
                    _ => return Err(self.type_error("in 右侧必须是对象")),
                };
                self.push(Value::Bool(self.has_property(&obj, &name)));
            }
            Op::InstanceOf => {
                let ctor = self.pop();
                let value = self.pop();
                let result = self.instance_of(&value, &ctor)?;
                self.push(Value::Bool(result));
            }
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::UShr => {
                let right = self.pop();
                let left = self.pop();
                let a = self.to_int32(&left)?;
                let b = self.to_uint32(&right)? & 0x1f;
                let result = match op {
                    Op::BitAnd => (a & self.to_int32(&right)?) as f64,
                    Op::BitOr => (a | self.to_int32(&right)?) as f64,
                    Op::BitXor => (a ^ self.to_int32(&right)?) as f64,
                    Op::Shl => (a.wrapping_shl(b)) as f64,
                    Op::Shr => (a.wrapping_shr(b)) as f64,
                    _ => ((a as u32).wrapping_shr(b)) as f64,
                };
                self.push(Value::Number(result));
            }
            Op::Call(count) => {
                let args = self.pop_args(*count);
                let callee = self.pop();
                let this = self.pop();
                self.call_from_bytecode(&callee, this, args)?;
            }
            Op::CallMethod(index, count) => {
                let name = self.const_str(*index);
                let args = self.pop_args(*count);
                let target = self.pop();
                let callee = self.get_property(&target, &name)?;
                self.call_from_bytecode(&callee, target, args)?;
            }
            Op::CallElem(count) => {
                let args = self.pop_args(*count);
                let key = self.pop();
                let target = self.pop();
                let name = self.to_property_key(&key)?;
                let callee = self.get_property(&target, &name)?;
                self.call_from_bytecode(&callee, target, args)?;
            }
            Op::CallArray => {
                let args_value = self.pop();
                let args = self.iterable_values(&args_value)?;
                let callee = self.pop();
                let this = self.pop();
                self.call_from_bytecode(&callee, this, args)?;
            }
            Op::CallMethodArray(index) => {
                let name = self.const_str(*index);
                let args_value = self.pop();
                let args = self.iterable_values(&args_value)?;
                let target = self.pop();
                let callee = self.get_property(&target, &name)?;
                self.call_from_bytecode(&callee, target, args)?;
            }
            Op::CallElemArray => {
                let args_value = self.pop();
                let args = self.iterable_values(&args_value)?;
                let key = self.pop();
                let target = self.pop();
                let name = self.to_property_key(&key)?;
                let callee = self.get_property(&target, &name)?;
                self.call_from_bytecode(&callee, target, args)?;
            }
            Op::New(count) => {
                let args = self.pop_args(*count);
                let callee = self.pop();
                self.construct_from_bytecode(&callee, args)?;
            }
            Op::NewArray => {
                let args_value = self.pop();
                let args = self.iterable_values(&args_value)?;
                let callee = self.pop();
                self.construct_from_bytecode(&callee, args)?;
            }
            Op::ArrayNew => {
                let array = Rc::new(RefCell::new(Object::array(
                    Some(self.builtins.array_proto.clone()),
                    Vec::new(),
                )));
                self.push(Value::Object(array));
            }
            Op::ArrayPush => {
                let value = self.pop();
                let array = self.pop();
                if let Value::Object(obj) = &array {
                    let mut borrowed = obj.borrow_mut();
                    if let Some(values) = borrowed.elements_mut() {
                        values.push(value);
                    }
                }
                self.push(array);
            }
            Op::ArraySpread => {
                let iterable = self.pop();
                let array = self.pop();
                let values = self.iterable_values(&iterable)?;
                if let Value::Object(obj) = &array {
                    let mut borrowed = obj.borrow_mut();
                    if let Some(target) = borrowed.elements_mut() {
                        for value in values {
                            target.push(if matches!(value, Value::Hole) {
                                Value::Undefined
                            } else {
                                value
                            });
                        }
                    }
                }
                self.push(array);
            }
            Op::ObjectNew => {
                let obj = Rc::new(RefCell::new(Object::new(Some(
                    self.builtins.object_proto.clone(),
                ))));
                self.push(Value::Object(obj));
            }
            Op::ObjectSet => {
                let value = self.pop();
                let key = self.pop();
                let target = self.pop();
                let name = self.to_property_key(&key)?;
                if let Value::Object(obj) = &target {
                    obj.borrow_mut().define_data(&name, value);
                }
                self.push(target);
            }
            Op::ObjectSetGetter | Op::ObjectSetSetter => {
                let function = self.pop();
                let key = self.pop();
                let target = self.pop();
                let name = self.to_property_key(&key)?;
                let is_getter = matches!(op, Op::ObjectSetGetter);
                if let Value::Object(obj) = &target {
                    let mut borrowed = obj.borrow_mut();
                    if let Some(prop) = borrowed.get_own_mut(&name) {
                        if is_getter {
                            prop.get = Some(function);
                        } else {
                            prop.set = Some(function);
                        }
                    } else {
                        let prop = Prop {
                            key: name,
                            value: Value::Undefined,
                            get: if is_getter { Some(function.clone()) } else { None },
                            set: if is_getter { None } else { Some(function) },
                            writable: false,
                            enumerable: true,
                            configurable: true,
                        };
                        borrowed.props.push(prop);
                    }
                }
                self.push(target);
            }
            Op::ObjectSpread => {
                let source = self.pop();
                let target = self.pop();
                self.copy_own_enumerable(&target, &source)?;
                self.push(target);
            }
            Op::DefineMethod | Op::DefineGetter | Op::DefineSetter => {
                let function = self.pop();
                let key = self.pop();
                let target = self.pop();
                let name = self.to_property_key(&key)?;
                if let Value::Object(obj) = &target {
                    if matches!(op, Op::DefineMethod) {
                        if let Value::Object(fn_obj) = &function {
                            let func = {
                                let borrowed_fn = fn_obj.borrow();
                                match &borrowed_fn.kind {
                                    ObjKind::Function(f) => Some(f.clone()),
                                    _ => None,
                                }
                            };
                            if let Some(func) = func {
                                let mut updated = (*func).clone();
                                updated.home = Some(obj.clone());
                                fn_obj.borrow_mut().kind = ObjKind::Function(Rc::new(updated));
                            }
                        }
                    }
                    let mut borrowed = obj.borrow_mut();
                    match op {
                        Op::DefineMethod => {
                            borrowed.define(Prop {
                                key: name,
                                value: function.clone(),
                                get: None,
                                set: None,
                                writable: true,
                                enumerable: false,
                                configurable: true,
                            });
                        }
                        _ => {
                            let is_getter = matches!(op, Op::DefineGetter);
                            if let Some(prop) = borrowed.get_own_mut(&name) {
                                if is_getter {
                                    prop.get = Some(function);
                                } else {
                                    prop.set = Some(function);
                                }
                                prop.enumerable = false;
                                prop.configurable = true;
                            } else {
                                borrowed.props.push(Prop {
                                    key: name,
                                    value: Value::Undefined,
                                    get: if is_getter { Some(function.clone()) } else { None },
                                    set: if is_getter { None } else { Some(function) },
                                    writable: false,
                                    enumerable: false,
                                    configurable: true,
                                });
                            }
                        }
                    }
                }
                self.push(target);
            }
            Op::Closure(index) => {
                let template = self.const_template(*index);
                let value = self.make_closure(template);
                self.push(value);
            }
            Op::ClassCreate(index) => {
                let super_value = self.pop();
                let template = self.const_template(*index);
                let ctor_value = self.make_closure(template.clone());
                let ctor_obj = ctor_value.as_object().unwrap();
                let super_proto: Option<Option<ObjRef>> = match &super_value {
                    Value::Undefined => Some(Some(self.builtins.object_proto.clone())),
                    Value::Null => Some(None),
                    Value::Object(super_obj) => {
                        let callable = super_obj.borrow().is_callable();
                        if !callable {
                            return Err(self.type_error("Class extends 的值不是构造函数或 null"));
                        }
                        let proto = self.get_property(&super_value, "prototype")?;
                        match proto {
                            Value::Object(proto_obj) => Some(Some(proto_obj)),
                            Value::Null => Some(None),
                            _ => Some(Some(self.builtins.object_proto.clone())),
                        }
                    }
                    _ => return Err(self.type_error("Class extends 的值不是构造函数或 null")),
                };
                let prototype = Rc::new(RefCell::new(Object::new(super_proto.flatten())));
                {
                    let mut borrowed = prototype.borrow_mut();
                    borrowed.define(Prop {
                        key: "constructor".to_string(),
                        value: ctor_value.clone(),
                        get: None,
                        set: None,
                        writable: true,
                        enumerable: false,
                        configurable: true,
                    });
                }
                {
                    let mut borrowed = ctor_obj.borrow_mut();
                    borrowed.define(Prop {
                        key: "prototype".to_string(),
                        value: Value::Object(prototype.clone()),
                        get: None,
                        set: None,
                        writable: false,
                        enumerable: false,
                        configurable: false,
                    });
                    if let Value::Object(super_obj) = &super_value {
                        borrowed.proto = Some(super_obj.clone());
                    }
                }
                // The constructor closes over the prototype for `super`.
                let func = {
                    let borrowed = ctor_obj.borrow();
                    match &borrowed.kind {
                        ObjKind::Function(f) => f.clone(),
                        _ => unreachable!(),
                    }
                };
                let mut updated = (*func).clone();
                updated.home = Some(prototype);
                ctor_obj.borrow_mut().kind = ObjKind::Function(Rc::new(updated));
                self.push(ctor_value);
            }
            Op::RegExp(pattern_index, flags_index) => {
                let pattern = self.const_str(*pattern_index);
                let flags = self.const_str(*flags_index);
                let regex = crate::regex::Regex::compile(&pattern, &flags)
                    .map_err(|message| self.syntax_error(&message))?;
                let obj = Rc::new(RefCell::new(Object {
                    proto: Some(self.builtins.regexp_proto.clone()),
                    props: Vec::new(),
                    kind: ObjKind::RegExp(Rc::new(regex)),
                    extensible: true,
                }));
                obj.borrow_mut().define_data("lastIndex", Value::Number(0.0));
                self.push(Value::Object(obj));
            }
            Op::UpdateProp(index, delta, prefix) => {
                let name = self.const_str(*index);
                let target = self.pop();
                let old = self.get_property(&target, &name)?;
                let old_number = self.to_number(&old)?;
                let new_number = old_number + *delta as f64;
                self.set_property(&target, &name, Value::Number(new_number))?;
                self.push(Value::Number(if *prefix { new_number } else { old_number }));
            }
            Op::UpdateElem(delta, prefix) => {
                let key = self.pop();
                let target = self.pop();
                let name = self.to_property_key(&key)?;
                let old = self.get_property(&target, &name)?;
                let old_number = self.to_number(&old)?;
                let new_number = old_number + *delta as f64;
                self.set_property(&target, &name, Value::Number(new_number))?;
                self.push(Value::Number(if *prefix { new_number } else { old_number }));
            }
            Op::ForInKeys => {
                let value = self.pop();
                let keys = self.enumerable_keys(&value);
                let values: Vec<Value> = keys.into_iter().map(|key| Value::from_string(key)).collect();
                let array = Rc::new(RefCell::new(Object::array(
                    Some(self.builtins.array_proto.clone()),
                    values,
                )));
                self.push(Value::Object(array));
            }
            Op::ForOfInit => {
                let value = self.pop();
                let iterator = self.make_iterator(&value)?;
                self.push(iterator);
            }
            Op::ForOfNext(target) => {
                let iterator = self.pop();
                let next = self.iterator_next(&iterator);
                match next {
                    Some(value) => self.push(value),
                    None => {
                        self.frames.last_mut().unwrap().ip = *target as usize;
                    }
                }
            }
            Op::RestArgs(from) => {
                let args = self
                    .frames
                    .last()
                    .map(|frame| frame.args.clone())
                    .unwrap_or_default();
                let start = (*from as usize).min(args.len());
                let values = args[start..].to_vec();
                let array = Rc::new(RefCell::new(Object::array(
                    Some(self.builtins.array_proto.clone()),
                    values,
                )));
                self.push(Value::Object(array));
            }
            Op::ArgAt(index) => {
                let value = self
                    .frames
                    .last()
                    .and_then(|frame| frame.args.get(*index as usize).cloned())
                    .unwrap_or(Value::Undefined);
                self.push(value);
            }
            Op::SliceFrom(from) => {
                let value = self.pop();
                let values = self.iterable_values(&value)?;
                let start = (*from as usize).min(values.len());
                let slice: Vec<Value> = values[start..]
                    .iter()
                    .map(|value| {
                        if matches!(value, Value::Hole) {
                            Value::Undefined
                        } else {
                            value.clone()
                        }
                    })
                    .collect();
                let array = Rc::new(RefCell::new(Object::array(
                    Some(self.builtins.array_proto.clone()),
                    slice,
                )));
                self.push(Value::Object(array));
            }
            Op::ObjectRest(keys_index) => {
                let value = self.pop();
                let joined = self.const_str(*keys_index);
                let excluded: Vec<&str> = if joined.is_empty() {
                    Vec::new()
                } else {
                    joined.split('\u{1}').collect()
                };
                let obj = Rc::new(RefCell::new(Object::new(Some(
                    self.builtins.object_proto.clone(),
                ))));
                if let Value::Object(source) = &value {
                    let borrowed = source.borrow();
                    for prop in &borrowed.props {
                        if prop.enumerable && !excluded.contains(&prop.key.as_str()) {
                            if prop.is_accessor() {
                                let get = prop.get.clone();
                                let set = prop.set.clone();
                                obj.borrow_mut().props.push(Prop {
                                    key: prop.key.clone(),
                                    value: Value::Undefined,
                                    get,
                                    set,
                                    writable: false,
                                    enumerable: true,
                                    configurable: true,
                                });
                            } else {
                                obj.borrow_mut().define_data(&prop.key, prop.value.clone());
                            }
                        }
                    }
                }
                self.push(Value::Object(obj));
            }
            Op::GetSuperProp(index) => {
                let name = self.const_str(*index);
                let (home_option, receiver) = {
                    let frame = self.frames.last().unwrap();
                    (
                        frame.func.as_ref().and_then(|func| func.home.clone()),
                        Env::this_value(&frame.env),
                    )
                };
                let home = home_option
                    .ok_or_else(|| self.type_error("super 只能在类方法中使用"))?;
                let super_proto = home.borrow().proto.clone();
                let value = match super_proto {
                    Some(proto) => self.get_property_from(proto, &name, &receiver)?,
                    None => Value::Undefined,
                };
                self.push(value);
            }
            Op::SuperCall(count) => {
                let args = self.pop_args(*count);
                self.super_call(args)?;
            }
            Op::SuperCallArray => {
                let args_value = self.pop();
                let args = self.iterable_values(&args_value)?;
                self.super_call(args)?;
            }
            other => {
                return Err(self.type_error(&format!("未实现的字节码指令 {other:?}")));
            }
        }
        Ok(())
    }

    pub fn get_property(&mut self, target: &Value, key: &str) -> Result<Value, JsError> {
        match target {
            Value::Undefined | Value::Null | Value::Hole => Err(self.type_error(&format!(
                "无法读取 undefined 或 null 的属性 '{key}'"
            ))),
            Value::Str(text) => {
                if key == "length" {
                    return Ok(Value::Number(text.encode_utf16().count() as f64));
                }
                if let Some(index) = array_index(key) {
                    let unit = text.encode_utf16().nth(index);
                    return Ok(match unit {
                        Some(unit) => Value::from_string(String::from_utf16_lossy(&[unit])),
                        None => Value::Undefined,
                    });
                }
                let proto = self.builtins.string_proto.clone();
                self.get_object_property(proto, key, target)
            }
            Value::Number(_) => {
                let proto = self.builtins.number_proto.clone();
                self.get_object_property(proto, key, target)
            }
            Value::Bool(_) => {
                let proto = self.builtins.boolean_proto.clone();
                self.get_object_property(proto, key, target)
            }
            Value::Object(obj) => self.get_object_property(obj.clone(), key, target),
        }
    }

    pub fn get_property_from(
        &mut self,
        start: ObjRef,
        key: &str,
        receiver: &Value,
    ) -> Result<Value, JsError> {
        self.get_object_property(start, key, receiver)
    }

    fn get_object_property(
        &mut self,
        mut obj: ObjRef,
        key: &str,
        receiver: &Value,
    ) -> Result<Value, JsError> {
        loop {
            // Functions create their `prototype` object lazily.
            let lazy_function = {
                let borrowed = obj.borrow();
                match &borrowed.kind {
                    ObjKind::Function(func) => {
                        if key == "prototype" && borrowed.get_own("prototype").is_none() {
                            Some(Some(func.clone()))
                        } else if key == "length" && borrowed.get_own("length").is_none() {
                            return Ok(Value::Number(func.arity as f64));
                        } else if key == "name" && borrowed.get_own("name").is_none() {
                            return Ok(Value::from_string(func.name.clone()));
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            if let Some(Some(func)) = lazy_function {
                let _ = self.function_prototype(&obj, &func);
            }
            let next_proto;
            {
                let borrowed = obj.borrow();
                match &borrowed.kind {
                    ObjKind::Array(values) | ObjKind::Arguments(values) => {
                        if key == "length" {
                            return Ok(Value::Number(values.len() as f64));
                        }
                        if let Some(index) = array_index(key) {
                            return Ok(match values.get(index) {
                                Some(Value::Hole) | None => Value::Undefined,
                                Some(value) => value.clone(),
                            });
                        }
                    }
                    ObjKind::Map(entries) => {
                        if key == "size" {
                            return Ok(Value::Number(entries.len() as f64));
                        }
                    }
                    ObjKind::Set(values) => {
                        if key == "size" {
                            return Ok(Value::Number(values.len() as f64));
                        }
                    }
                    ObjKind::Boxed(inner) => {
                        if let Value::Str(text) = inner {
                            if key == "length" {
                                return Ok(Value::Number(text.encode_utf16().count() as f64));
                            }
                            if let Some(index) = array_index(key) {
                                let unit = text.encode_utf16().nth(index);
                                return Ok(match unit {
                                    Some(unit) => {
                                        Value::from_string(String::from_utf16_lossy(&[unit]))
                                    }
                                    None => Value::Undefined,
                                });
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(prop) = borrowed.get_own(key) {
                    if prop.is_accessor() {
                        let getter = prop.get.clone();
                        drop(borrowed);
                        return match getter {
                            Some(getter) => self.call_value(&getter, receiver.clone(), &[]),
                            None => Ok(Value::Undefined),
                        };
                    }
                    return Ok(prop.value.clone());
                }
                next_proto = borrowed.proto.clone();
            }
            match next_proto {
                Some(proto) => obj = proto,
                None => return Ok(Value::Undefined),
            }
        }
    }

    pub fn set_property(
        &mut self,
        target: &Value,
        key: &str,
        value: Value,
    ) -> Result<(), JsError> {
        match target {
            Value::Undefined | Value::Null | Value::Hole => Err(self.type_error(&format!(
                "无法设置 undefined 或 null 的属性 '{key}'"
            ))),
            Value::Object(obj) => self.set_object_property(obj.clone(), key, value, target),
            _ => Ok(()),
        }
    }

    fn set_object_property(
        &mut self,
        obj: ObjRef,
        key: &str,
        value: Value,
        receiver: &Value,
    ) -> Result<(), JsError> {
        let is_dense = {
            let borrowed = obj.borrow();
            matches!(borrowed.kind, ObjKind::Array(_) | ObjKind::Arguments(_))
        };
        if is_dense {
            if key == "length" {
                let number = self.to_number(&value)?;
                if number.is_nan() || number < 0.0 || number.is_infinite() || number.fract() != 0.0 {
                    return Err(self.range_error("无效的数组长度"));
                }
                let length = number as usize;
                let mut borrowed = obj.borrow_mut();
                if let Some(values) = borrowed.elements_mut() {
                    values.resize(length, Value::Hole);
                }
                return Ok(());
            }
            if let Some(index) = array_index(key) {
                let mut borrowed = obj.borrow_mut();
                if let Some(values) = borrowed.elements_mut() {
                    if index >= values.len() {
                        values.resize(index + 1, Value::Hole);
                    }
                    values[index] = value;
                    return Ok(());
                }
            }
        }
        // Look for an inherited setter or a non-writable property.
        let mut cursor = Some(obj.clone());
        let mut accessor_setter: Option<Option<Value>> = None;
        let mut blocked = false;
        while let Some(current) = cursor {
            let next = {
                let borrowed = current.borrow();
                if let Some(prop) = borrowed.get_own(key) {
                    if prop.is_accessor() {
                        accessor_setter = Some(prop.set.clone());
                        None
                    } else if !prop.writable {
                        blocked = true;
                        None
                    } else {
                        None
                    }
                } else {
                    borrowed.proto.clone()
                }
            };
            if accessor_setter.is_some() || blocked {
                break;
            }
            cursor = next;
        }
        if let Some(Some(setter)) = accessor_setter {
            self.call_value(&setter, receiver.clone(), &[value])?;
            return Ok(());
        }
        if accessor_setter.is_some() || blocked {
            return Ok(());
        }
        let mut borrowed = obj.borrow_mut();
        if let Some(prop) = borrowed.get_own_mut(key) {
            prop.value = value;
        } else if borrowed.extensible {
            borrowed.define_data(key, value);
        }
        Ok(())
    }

    fn get_element(&mut self, target: &Value, key: &Value) -> Result<Value, JsError> {
        let name = self.to_property_key(key)?;
        self.get_property(target, &name)
    }

    fn set_element(&mut self, target: &Value, key: &Value, value: Value) -> Result<(), JsError> {
        let name = self.to_property_key(key)?;
        self.set_property(target, &name, value)
    }

    fn delete_property(&mut self, target: &Value, key: &str) -> Result<bool, JsError> {
        match target {
            Value::Object(obj) => {
                let mut borrowed = obj.borrow_mut();
                if let Some(index) = array_index(key) {
                    if let Some(values) = borrowed.elements_mut() {
                        if index < values.len() {
                            values[index] = Value::Hole;
                        }
                        return Ok(true);
                    }
                }
                if matches!(borrowed.kind, ObjKind::Array(_) | ObjKind::Arguments(_))
                    && key == "length"
                {
                    return Ok(false);
                }
                if let Some(position) = borrowed.props.iter().position(|prop| prop.key == key) {
                    if borrowed.props[position].configurable {
                        borrowed.props.remove(position);
                        return Ok(true);
                    }
                    return Ok(false);
                }
                Ok(true)
            }
            _ => Ok(true),
        }
    }

    pub fn has_property(&self, obj: &ObjRef, key: &str) -> bool {
        let mut cursor = Some(obj.clone());
        while let Some(current) = cursor {
            let borrowed = current.borrow();
            match &borrowed.kind {
                ObjKind::Array(values) | ObjKind::Arguments(values) => {
                    if key == "length" {
                        return true;
                    }
                    if let Some(index) = array_index(key) {
                        if matches!(values.get(index), Some(value) if !matches!(value, Value::Hole)) {
                            return true;
                        }
                    }
                }
                ObjKind::Map(entries) => {
                    if key == "size" {
                        return true;
                    }
                    let _ = entries;
                }
                ObjKind::Set(values) => {
                    if key == "size" {
                        return true;
                    }
                    let _ = values;
                }
                ObjKind::Boxed(Value::Str(text)) => {
                    if key == "length" {
                        return true;
                    }
                    if let Some(index) = array_index(key) {
                        if index < text.encode_utf16().count() {
                            return true;
                        }
                    }
                }
                _ => {}
            }
            if borrowed.get_own(key).is_some() {
                return true;
            }
            cursor = borrowed.proto.clone();
        }
        false
    }

    pub fn own_keys(&self, obj: &ObjRef, only_enumerable: bool) -> Vec<String> {
        let borrowed = obj.borrow();
        let mut keys = Vec::new();
        match &borrowed.kind {
            ObjKind::Array(values) | ObjKind::Arguments(values) => {
                if !only_enumerable || true {
                    for (index, value) in values.iter().enumerate() {
                        if !matches!(value, Value::Hole) {
                            keys.push(numfmt::number_to_string(index as f64));
                        }
                    }
                }
            }
            ObjKind::Boxed(Value::Str(text)) => {
                for index in 0..text.encode_utf16().count() {
                    keys.push(numfmt::number_to_string(index as f64));
                }
            }
            _ => {}
        }
        for prop in &borrowed.props {
            if !only_enumerable || prop.enumerable {
                if prop.key.starts_with("@@sym#") {
                    continue;
                }
                if !keys.contains(&prop.key) {
                    keys.push(prop.key.clone());
                }
            }
        }
        keys
    }

    fn enumerable_keys(&self, value: &Value) -> Vec<String> {
        let mut keys = Vec::new();
        match value {
            Value::Str(text) => {
                for index in 0..text.encode_utf16().count() {
                    keys.push(numfmt::number_to_string(index as f64));
                }
            }
            Value::Object(obj) => {
                let mut cursor = Some(obj.clone());
                while let Some(current) = cursor {
                    let own = self.own_keys(&current, true);
                    for key in own {
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                    cursor = current.borrow().proto.clone();
                }
            }
            _ => {}
        }
        keys
    }

    pub fn iterable_values(&mut self, value: &Value) -> Result<Vec<Value>, JsError> {
        match value {
            Value::Str(text) => Ok(text.chars().map(|c| Value::from_string(c.to_string())).collect()),
            Value::Object(obj) => {
                let is_iterator = {
                    let borrowed = obj.borrow();
                    matches!(borrowed.kind, ObjKind::Iterator(_))
                };
                if is_iterator {
                    let mut values = Vec::new();
                    while let Some(next) = self.iterator_next(value) {
                        values.push(next);
                    }
                    return Ok(values);
                }
                let is_generator = {
                    let borrowed = obj.borrow();
                    matches!(borrowed.kind, ObjKind::Generator(_))
                };
                if is_generator {
                    let mut values = Vec::new();
                    loop {
                        let step = self.generator_step(value, 0, Value::Undefined)?;
                        let done = self.get_property(&step, "done")?.truthy();
                        if done {
                            break;
                        }
                        values.push(self.get_property(&step, "value")?);
                    }
                    return Ok(values);
                }
                let borrowed = obj.borrow();
                match &borrowed.kind {
                    ObjKind::Array(values) | ObjKind::Arguments(values) => Ok(values
                        .iter()
                        .map(|value| {
                            if matches!(value, Value::Hole) {
                                Value::Undefined
                            } else {
                                value.clone()
                            }
                        })
                        .collect()),
                    ObjKind::Set(values) => Ok(values.clone()),
                    ObjKind::Map(entries) => Ok(entries
                        .iter()
                        .map(|(key, value)| {
                            let pair = Rc::new(RefCell::new(Object::array(
                                Some(self.builtins.array_proto.clone()),
                                vec![key.clone(), value.clone()],
                            )));
                            Value::Object(pair)
                        })
                        .collect()),
                    _ => {
                        drop(borrowed);
                        let key = self.symbol_iterator.clone();
                        if !key.is_empty() {
                            let method = self.get_property(value, &key)?;
                            if method.is_callable() {
                                let iterator = self.call_value(&method, value.clone(), &[])?;
                                let mut values = Vec::new();
                                let mut guard = 0usize;
                                loop {
                                    guard += 1;
                                    if guard > 1_000_000 {
                                        break;
                                    }
                                    let next = self.get_property(&iterator, "next")?;
                                    let step = self.call_value(&next, iterator.clone(), &[])?;
                                    let done = self.get_property(&step, "done")?.truthy();
                                    if done {
                                        break;
                                    }
                                    values.push(self.get_property(&step, "value")?);
                                }
                                return Ok(values);
                            }
                        }
                        Err(self.type_error("值不可迭代"))
                    }
                }
            }
            _ => Err(self.type_error("值不可迭代")),
        }
    }

    pub fn make_iterator(&mut self, value: &Value) -> Result<Value, JsError> {
        let state = match value {
            Value::Str(text) => IteratorState::Indexed {
                values: text.chars().map(|c| Value::from_string(c.to_string())).collect(),
                index: 0,
            },
            Value::Object(obj) => {
                let borrowed = obj.borrow();
                match &borrowed.kind {
                    ObjKind::Array(values) | ObjKind::Arguments(values) => IteratorState::Indexed {
                        values: values.clone(),
                        index: 0,
                    },
                    ObjKind::Set(values) => IteratorState::Indexed {
                        values: values.clone(),
                        index: 0,
                    },
                    ObjKind::Map(entries) => IteratorState::Entries {
                        pairs: entries.clone(),
                        index: 0,
                    },
                    ObjKind::Iterator(_) | ObjKind::Generator(_) => {
                        drop(borrowed);
                        return Ok(value.clone());
                    }
                    _ => return Err(self.type_error("值不可迭代")),
                }
            }
            _ => return Err(self.type_error("值不可迭代")),
        };
        let iterator = Rc::new(RefCell::new(Object {
            proto: Some(self.builtins.iterator_proto.clone()),
            props: Vec::new(),
            kind: ObjKind::Iterator(state),
            extensible: true,
        }));
        Ok(Value::Object(iterator))
    }

    pub fn iterator_next(&mut self, iterator: &Value) -> Option<Value> {
        let obj = match iterator {
            Value::Object(obj) => obj.clone(),
            _ => return None,
        };
        let is_generator = matches!(obj.borrow().kind, ObjKind::Generator(_));
        if is_generator {
            return match self.generator_step(iterator, 0, Value::Undefined) {
                Ok(step) => {
                    let done = self
                        .get_property(&step, "done")
                        .map(|value| value.truthy())
                        .unwrap_or(true);
                    if done {
                        None
                    } else {
                        self.get_property(&step, "value").ok()
                    }
                }
                Err(_) => None,
            };
        }
        let mut borrowed = obj.borrow_mut();
        let state = match &mut borrowed.kind {
            ObjKind::Iterator(state) => state,
            _ => return None,
        };
        match state {
            IteratorState::Indexed { values, index } => {
                if *index < values.len() {
                    let value = values[*index].clone();
                    *index += 1;
                    Some(if matches!(value, Value::Hole) {
                        Value::Undefined
                    } else {
                        value
                    })
                } else {
                    None
                }
            }
            IteratorState::Entries { pairs, index } => {
                if *index < pairs.len() {
                    let (key, value) = pairs[*index].clone();
                    *index += 1;
                    let pair = Rc::new(RefCell::new(Object::array(
                        Some(self.builtins.array_proto.clone()),
                        vec![key, value],
                    )));
                    Some(Value::Object(pair))
                } else {
                    None
                }
            }
            IteratorState::Range {
                start: _,
                current,
                end,
                step,
            } => {
                if (*step > 0.0 && *current < *end) || (*step < 0.0 && *current > *end) {
                    let value = *current;
                    *current += *step;
                    Some(Value::Number(value))
                } else {
                    None
                }
            }
        }
    }

    fn copy_own_enumerable(&mut self, target: &Value, source: &Value) -> Result<(), JsError> {
        let keys: Vec<String> = match source {
            Value::Str(text) => (0..text.encode_utf16().count())
                .map(|index| numfmt::number_to_string(index as f64))
                .collect(),
            Value::Object(obj) => self.own_keys(obj, true),
            Value::Undefined | Value::Null => return Ok(()),
            _ => return Ok(()),
        };
        for key in keys {
            let value = self.get_property(source, &key)?;
            if let Value::Object(obj) = target {
                obj.borrow_mut().define_data(&key, value);
            }
        }
        Ok(())
    }

    fn loose_equals(&mut self, left: &Value, right: &Value) -> Result<bool, JsError> {
        let left = normalize_hole(left);
        let right = normalize_hole(right);
        match (left, right) {
            (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => Ok(true),
            (Value::Number(a), Value::Number(b)) => Ok(a == b),
            (Value::Str(a), Value::Str(b)) => Ok(a == b),
            (Value::Bool(a), Value::Bool(b)) => Ok(a == b),
            (Value::Object(a), Value::Object(b)) => Ok(Rc::ptr_eq(a, b)),
            (Value::Number(a), Value::Str(b)) => {
                Ok(*a == numfmt::parse_number(b).unwrap_or(f64::NAN))
            }
            (Value::Str(a), Value::Number(b)) => {
                Ok(numfmt::parse_number(a).unwrap_or(f64::NAN) == *b)
            }
            (Value::Bool(a), other) => {
                let number = Value::Number(if *a { 1.0 } else { 0.0 });
                self.loose_equals(&number, other)
            }
            (other, Value::Bool(b)) => {
                let number = Value::Number(if *b { 1.0 } else { 0.0 });
                self.loose_equals(other, &number)
            }
            (Value::Object(_), Value::Str(_) | Value::Number(_)) => {
                let primitive = self.to_primitive(left, "default")?;
                self.loose_equals(&primitive, right)
            }
            (Value::Str(_) | Value::Number(_), Value::Object(_)) => {
                let primitive = self.to_primitive(right, "default")?;
                self.loose_equals(left, &primitive)
            }
            _ => Ok(false),
        }
    }

    fn relational(&mut self, left: &Value, right: &Value, op: &Op) -> Result<bool, JsError> {
        let left_primitive = self.to_primitive(left, "number")?;
        let right_primitive = self.to_primitive(right, "number")?;
        if let (Value::Str(a), Value::Str(b)) = (&left_primitive, &right_primitive) {
            let ordering = a.cmp(b);
            return Ok(match op {
                Op::Lt => ordering.is_lt(),
                Op::Gt => ordering.is_gt(),
                Op::Le => ordering.is_le(),
                _ => ordering.is_ge(),
            });
        }
        let a = self.to_number(&left_primitive)?;
        let b = self.to_number(&right_primitive)?;
        if a.is_nan() || b.is_nan() {
            return Ok(false);
        }
        Ok(match op {
            Op::Lt => a < b,
            Op::Gt => a > b,
            Op::Le => a <= b,
            _ => a >= b,
        })
    }

    fn instance_of(&mut self, value: &Value, ctor: &Value) -> Result<bool, JsError> {
        let ctor_obj = match ctor {
            Value::Object(obj) if obj.borrow().is_callable() => obj.clone(),
            _ => return Err(self.type_error("instanceof 右侧不是可调用对象")),
        };
        let prototype = self.get_property(&Value::Object(ctor_obj), "prototype")?;
        let prototype_obj = match prototype {
            Value::Object(obj) => obj,
            _ => return Err(self.type_error("instanceof 的 prototype 不是对象")),
        };
        let mut cursor = match value {
            Value::Object(obj) => obj.borrow().proto.clone(),
            _ => return Ok(false),
        };
        while let Some(current) = cursor {
            if Rc::ptr_eq(&current, &prototype_obj) {
                return Ok(true);
            }
            cursor = current.borrow().proto.clone();
        }
        Ok(false)
    }

    fn super_constructor_value(&mut self) -> Result<Value, JsError> {
        let home = {
            let frame = self.frames.last().unwrap();
            frame
                .func
                .as_ref()
                .and_then(|func| func.home.clone())
                .ok_or_else(|| self.type_error("super 只能在类方法中使用"))?
        };
        let super_proto = home.borrow().proto.clone();
        let super_proto = super_proto.ok_or_else(|| self.type_error("super 没有父类"))?;
        let home_is_function = matches!(home.borrow().kind, ObjKind::Function(_));
        if home_is_function {
            Ok(Value::Object(super_proto))
        } else {
            self.get_property(&Value::Object(super_proto), "constructor")
        }
    }

    fn super_call(&mut self, args: Vec<Value>) -> Result<(), JsError> {
        let this = Env::this_value(&self.current_env());
        let callee = self.super_constructor_value()?;
        let result = self.call_super_constructor(&callee, this, &args)?;
        self.push(result);
        Ok(())
    }
}

fn normalize_hole(value: &Value) -> &Value {
    if matches!(value, Value::Hole) {
        &Value::Undefined
    } else {
        value
    }
}

fn js_pow(base: f64, exponent: f64) -> f64 {
    if exponent == 0.0 {
        1.0
    } else if base == 1.0 {
        1.0
    } else if base == -1.0 && exponent.is_infinite() {
        f64::NAN
    } else {
        base.powf(exponent)
    }
}
