//! Runs a fetched page's scripts against a live DOM tree with `vantheor-js`
//! and `vantheor-dom`, then serializes the tree back to HTML for the kernel
//! layout engine.
//!
//! The DOM implementation is the same `no_std` crate the Windows shell uses:
//! `getElementById`, `querySelector(All)`, `createElement`/`appendChild`,
//! `innerHTML`/`textContent`/`setAttribute`, event listeners and
//! `document.write` all work inside the kernel browser. External `<script src>`
//! resources are not fetched on the kernel side (the request path stays one
//! blocking document fetch); inline scripts, Promise jobs and DOM mutations
//! run before layout.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use vantheor_dom::api as dom_api;
use vantheor_dom::dom::*;
use vantheor_js::builtins;
use vantheor_js::value::{NativeFn, ObjKind, ObjRef, Value};
use vantheor_js::vm::Vm;
use vantheor_js::{Engine, JsError};

/// Largest inline script source accepted.
const MAX_SOURCE: usize = 32 * 1024;
/// Console lines appended to the page.
const MAX_CONSOLE_LINES: usize = 20;

/// Transforms `html` by running its inline scripts against a DOM tree.
/// Returns the original source unchanged when the page has no scripts.
pub fn run(html: &str, base_url: &str) -> String {
    if !contains_ignore_case(html, "<script") {
        return html.to_string();
    }
    let mut engine = Engine::new();
    engine.set_step_limit(2_000_000);
    let dom = dom_api::create(engine.vm_mut(), html, base_url);
    let document_value = Value::Object(dom.document.clone());
    dom_api::install_document_writers(engine.vm_mut(), &dom.document);
    engine.set_global("document", document_value.clone());

    let location = engine.vm().new_object();
    location
        .borrow_mut()
        .define_data("href", Value::from_string(base_url.to_string()));
    location
        .borrow_mut()
        .define_data("search", Value::from_string(String::new()));
    location
        .borrow_mut()
        .define_data("pathname", Value::from_string(String::new()));
    engine.set_global("location", Value::Object(location));

    if let Some(global) = engine.global("globalThis") {
        if let Value::Object(obj) = &global {
            for (name, arity, function) in [
                (
                    "addEventListener",
                    2u32,
                    dom_api::element_add_listener as NativeFn,
                ),
                ("removeEventListener", 2, dom_api::element_remove_listener),
                ("dispatchEvent", 1, dom_api::element_dispatch_event),
            ] {
                let method = bound_native(engine.vm(), name, arity, function, &document_value);
                obj.borrow_mut().define_method(name, method);
            }
        }
        engine.set_global("window", global.clone());
        engine.set_global("self", global);
    }

    let mut executed = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut console: Vec<String> = Vec::new();
    for script in find_by_tag(&dom.document, "script") {
        if let Some(kind) = get_attr(&script, "type") {
            let trimmed = kind.trim().to_ascii_lowercase();
            if trimmed == "module" {
                errors.push("跳过 type=\"module\" 脚本（不支持 ES 模块）".to_string());
                continue;
            }
            if !trimmed.is_empty()
                && !matches!(
                    trimmed.as_str(),
                    "text/javascript"
                        | "application/javascript"
                        | "text/ecmascript"
                        | "application/ecmascript"
                )
            {
                continue;
            }
        }
        if get_attr(&script, "src").filter(|src| !src.trim().is_empty()).is_some() {
            errors.push("外链脚本未在核内抓取".to_string());
            continue;
        }
        let source = match hidden(&script, "__script_text__") {
            Some(Value::Str(text)) => text.to_string(),
            _ => continue,
        };
        if source.trim().is_empty() {
            continue;
        }
        if source.len() > MAX_SOURCE {
            errors.push("脚本过大，已跳过".to_string());
            continue;
        }
        set_hidden(
            &dom.document,
            HIDDEN_CURRENT_SCRIPT,
            Value::Object(script.clone()),
        );
        let label = format!("{base_url}#script{executed}");
        let result = engine.eval_named(&source, &label);
        executed += 1;
        console.extend(engine.take_output());
        if let Err(error) = result {
            errors.push(error.message());
        }
    }
    set_hidden(&dom.document, HIDDEN_CURRENT_SCRIPT, Value::Null);
    let _ = dispatch_event(engine.vm_mut(), &dom.document, "DOMContentLoaded", true);
    if let Some(Value::Object(global)) = engine.global("globalThis") {
        let handler = global
            .borrow()
            .get_own("onload")
            .map(|prop| prop.value.clone());
        if let Some(handler) = handler {
            if handler.is_callable() {
                if let Err(error) = engine.vm_mut().call_value(&handler, Value::Undefined, &[]) {
                    errors.push(error.message());
                }
            }
        }
    }
    console.extend(engine.take_output());
    if console.len() > MAX_CONSOLE_LINES {
        console.truncate(MAX_CONSOLE_LINES);
    }
    if executed == 0 && errors.is_empty() {
        return html.to_string();
    }
    let mut rebuilt = serialize(&dom.document);
    if !console.is_empty() || !errors.is_empty() {
        rebuilt.push_str("<hr><h2>Script output</h2>");
        for line in &console {
            rebuilt.push_str("<p>");
            escape_into(line, &mut rebuilt);
            rebuilt.push_str("</p>");
        }
        for error in &errors {
            rebuilt.push_str("<p>script error: ");
            escape_into(error, &mut rebuilt);
            rebuilt.push_str("</p>");
        }
    }
    rebuilt
}

fn bound_native(vm: &Vm, name: &str, arity: u32, function: NativeFn, bound: &Value) -> Value {
    let obj = builtins::native_object(vm, name, arity, function);
    {
        let mut borrowed = obj.borrow_mut();
        if let ObjKind::Function(func) = &borrowed.kind {
            let mut updated = (**func).clone();
            updated.bound_this = Some(bound.clone());
            borrowed.kind = ObjKind::Function(Rc::new(updated));
        }
    }
    let _ = RefCell::new(0);
    Value::Object(obj)
}

fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    (0..=haystack.len() - needle.len())
        .any(|index| haystack[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

fn escape_into(text: &str, out: &mut String) {
    for character in text.chars() {
        match character {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            _ => out.push(character),
        }
    }
}

/// Self-check run at boot: proves inline scripts execute against the DOM
/// (`getElementById`, `querySelector`, `createElement`/`appendChild`,
/// `setAttribute`, `addEventListener`/`click`, `document.write`,
/// `document.title`) and that Promise jobs drain before layout.
pub fn selftest() -> Result<(), &'static str> {
    let html = "<html><head><title>T</title></head><body>\
<div id=\"app\" class=\"box\">old</div>\
<script>\
document.title = 'Ran';\
document.getElementById('app').textContent = 'new';\
document.querySelector('.box').setAttribute('data-ok', '1');\
var p = document.createElement('p'); p.id = 'added'; p.textContent = 'added'; document.body.appendChild(p);\
document.getElementById('app').addEventListener('click', function() { document.title = 'Clicked'; });\
document.getElementById('app').click();\
document.write('<p>' + (1 + 2) + '</p>');\
Promise.resolve('ok').then(function(v) { console.log('promise:' + v); });\
</script>\
</body></html>";
    let out = run(html, "about:selftest");
    if !out.contains("<p>3</p>") {
        return Err("document.write did not splice output");
    }
    if !out.contains("<title>Clicked</title>") {
        return Err("document.title did not update from the click listener");
    }
    if !out.contains("data-ok=\"1\"") || !out.contains(">new<") {
        return Err("DOM query or mutation did not reach the serialized page");
    }
    if !out.contains("<p id=\"added\">added</p>") {
        return Err("createElement/appendChild did not serialize");
    }
    if !out.contains("promise:ok") {
        return Err("promise job did not drain");
    }
    Ok(())
}
