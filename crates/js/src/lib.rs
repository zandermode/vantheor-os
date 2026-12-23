//! VANTHEOR's JavaScript engine: lexer, parser, bytecode compiler and VM.
//!
//! The engine is a tree-free stack machine with closures, prototypes, classes,
//! exceptions (`try`/`catch`/`finally`), Promises and microtasks, `async`/
//! `await` with real frame suspension, generators (`function*` / `yield`),
//! `Symbol` (including `Symbol.iterator` and the well-known symbols) and the
//! standard library the browser shell needs (Object, Array, String, Number,
//! Math, JSON, Date, RegExp, Map, Set, Error, console). It is `no_std` plus
//! `alloc`, so the kernel and the Windows shell embed the same crate.
//!
//! Boundaries are stated rather than implied:
//!
//! * execution is single-threaded with a synchronous host: Promises settle via
//!   the microtask queue drained after each script and at `await`; there are no
//!   timers or I/O in the engine itself;
//! * objects are reference counted (`Rc`); cycles reachable from the realm's
//!   roots (globals, prototypes, closures, DOM handles) are broken when the
//!   engine is torn down, but a cycle created and abandoned inside a running
//!   script is not collected mid-run (no incremental cycle collector);
//! * `for..of`, spread and `Array.from` understand arrays, strings,
//!   `arguments`, `Map`, `Set`, generators, the built-in iterators and custom
//!   `Symbol.iterator` objects; `yield*` delegates to any iterable and returns
//!   its completion value;
//! * regular expressions cover literals, classes, anchors, groups,
//!   alternation and greedy/lazy quantifiers; lookaround and backreferences are
//!   refused at compile time;
//! * every script runs under an instruction budget so a runaway loop becomes a
//!   catchable `RangeError` instead of freezing the host.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod ast;
pub mod builtins;
pub mod bytecode;
pub mod compiler;
pub mod lexer;
pub mod math;
pub mod numfmt;
pub mod parser;
pub mod regex;
pub mod value;
pub mod vm;

#[cfg(test)]
mod tests;

pub use value::{JsError, Value};
pub use vm::Vm;

/// One JavaScript realm: global object, prototypes and console capture.
pub struct Engine {
    vm: Vm,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Engine {
        Engine { vm: Vm::new() }
    }

    /// Evaluates a script and returns its completion value.
    pub fn eval(&mut self, source: &str) -> Result<Value, JsError> {
        self.vm.eval(source)
    }

    pub fn eval_named(&mut self, source: &str, name: &str) -> Result<Value, JsError> {
        self.vm.eval_named(source, name)
    }

    /// Lines written through `console.log` and friends since the last drain.
    pub fn take_output(&mut self) -> alloc::vec::Vec<alloc::string::String> {
        self.vm.take_output()
    }

    pub fn set_step_limit(&mut self, limit: u64) {
        self.vm.set_step_limit(limit);
    }

    /// Supplies the wall clock in milliseconds for `Date.now()` / `new Date()`.
    pub fn set_clock(&mut self, clock: alloc::boxed::Box<dyn Fn() -> f64>) {
        self.vm.clock = Some(clock);
    }

    pub fn global(&mut self, name: &str) -> Option<Value> {
        value::Env::lookup(&self.vm.globals, name)
    }

    pub fn set_global(&mut self, name: &str, value: Value) {
        value::Env::declare(&self.vm.globals, name, value.clone());
        self.vm.global_obj.borrow_mut().define_data(name, value);
    }

    pub fn vm(&self) -> &Vm {
        &self.vm
    }

    pub fn vm_mut(&mut self) -> &mut Vm {
        &mut self.vm
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Break the cycles held by globals, prototypes and closures so the
        // object graph is actually released when the engine goes away.
        self.vm.teardown();
    }
}

/// Convenience used by hosts and tests: evaluates and returns the completion
/// value converted to a string (`undefined` becomes `"undefined"`).
pub fn eval_to_string(engine: &mut Engine, source: &str) -> Result<alloc::string::String, JsError> {
    let value = engine.eval(source)?;
    engine.vm.to_string(&value)
}
