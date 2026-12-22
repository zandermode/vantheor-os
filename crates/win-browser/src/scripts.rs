//! Runs a page's `<script>` elements in the Windows browser shell.
//!
//! The HTML parser skips script bodies, so this module extracts them with
//! `vantheor_browser::script`, evaluates each one in document order inside one
//! shared `vantheor_js::Engine`, and splices `document.write` output back into
//! the source where the script element stood. Console output and script errors
//! are appended to the page so both the window and `--shot` show them.
//!
//! The host surface is deliberately small: `document.title`, `document.write`,
//! `document.writeln`, `document.URL`, `location.href` and the engine's own
//! `console`. `document.getElementById` / `querySelector` return `null`
//! because there is no DOM tree to query; that boundary is stated in the crate
//! docs rather than hidden.

use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use vantheor_browser::script::extract_scripts;
use vantheor_js::builtins;
use vantheor_js::value::{NativeFn, ObjKind, ObjRef, Value};
use vantheor_js::{Engine, JsError, Vm};

/// Largest script source accepted; bigger bundles are skipped rather than
/// stalling the synchronous navigation.
const MAX_SOURCE: usize = 64 * 1024;
/// Console lines kept for the page footer.
const MAX_CONSOLE_LINES: usize = 50;

pub struct Outcome {
    pub html: String,
    pub errors: Vec<String>,
    pub console: Vec<String>,
    pub executed: usize,
}

pub fn execute(html: &str, base_url: &str) -> Outcome {
    let scripts = extract_scripts(html.as_bytes());
    let mut outcome = Outcome {
        html: html.to_string(),
        errors: Vec::new(),
        console: Vec::new(),
        executed: 0,
    };
    if scripts.count() == 0 {
        return outcome;
    }
    if scripts.truncated() {
        outcome.errors.push("脚本超过提取上限，已跳过".to_string());
        return outcome;
    }
    let mut engine = Engine::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0);
    engine.set_clock(Box::new(move || now));
    engine.set_step_limit(2_000_000);

    let document = engine.vm().new_object();
    let writes = engine.vm().new_array(Vec::new());
    document.borrow_mut().define_data("__writes__", writes);
    document
        .borrow_mut()
        .define_data("title", Value::from_string(initial_title(html)));
    document
        .borrow_mut()
        .define_data("URL", Value::from_string(base_url.to_string()));
    for (name, arity, function) in [
        ("write", 1u32, document_write as NativeFn),
        ("writeln", 1, document_writeln),
        ("getElementById", 1, document_null),
        ("querySelector", 1, document_null),
        ("querySelectorAll", 1, empty_array),
        ("getElementsByClassName", 0, empty_array),
        ("getElementsByTagName", 0, empty_array),
        ("addEventListener", 2, noop),
        ("removeEventListener", 2, noop),
    ] {
        let native = Value::Object(builtins::native_object(engine.vm(), name, arity, function));
        document.borrow_mut().define_method(name, native);
    }
    engine.set_global("document", Value::Object(document.clone()));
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
    // `window` is the global object; page scripts attach event listeners to it.
    if let Some(global) = engine.global("globalThis") {
        for name in ["addEventListener", "removeEventListener"] {
            let native =
                Value::Object(builtins::native_object(engine.vm(), name, 2, noop));
            if let Value::Object(obj) = &global {
                obj.borrow_mut().define_method(name, native);
            }
        }
        engine.set_global("window", global.clone());
        engine.set_global("self", global);
    }
    for name in ["localStorage", "sessionStorage"] {
        let storage = engine.vm().new_object();
        let storage_value = Value::Object(storage.clone());
        for (method, arity, function) in [
            ("getItem", 1u32, storage_get as NativeFn),
            ("setItem", 2, storage_set),
            ("removeItem", 1, storage_remove),
            ("clear", 0, storage_clear),
        ] {
            let native = bound_native(engine.vm(), method, arity, function, &storage_value);
            storage.borrow_mut().define_method(method, native);
        }
        engine.set_global(name, storage_value);
    }

    let mut rebuilt = String::with_capacity(html.len());
    let mut cursor = 0usize;
    for index in 0..scripts.count() {
        let script = scripts.script(index).unwrap();
        let element_start = script.element_start as usize;
        let element_end = script.element_end as usize;
        if element_start < cursor || element_end > html.len() {
            continue;
        }
        rebuilt.push_str(&html[cursor..element_start]);
        cursor = element_end;
        if !script.executable {
            continue;
        }
        let (source, label) = if script.src_end > script.src_start {
            let src = scripts.src(&script).to_string();
            let target = crate::fetch::resolve(base_url, &src);
            match crate::fetch::fetch_text(&target) {
                Ok((text, _)) => (text, target),
                Err(error) => {
                    outcome.errors.push(format!("脚本 {src} 加载失败：{error}"));
                    continue;
                }
            }
        } else {
            (
                scripts.text(&script).to_string(),
                format!("{base_url}#script{index}"),
            )
        };
        if source.len() > MAX_SOURCE {
            outcome.errors.push(format!("脚本过大（{} 字节），已跳过", source.len()));
            continue;
        }
        let _ = take_writes(&document);
        let result = engine.eval_named(&source, &label);
        outcome.executed += 1;
        let written = take_writes(&document);
        if !written.is_empty() {
            rebuilt.push_str(&written);
        }
        if let Err(error) = result {
            outcome.errors.push(error.message());
        }
    }
    if cursor <= html.len() {
        rebuilt.push_str(&html[cursor..]);
    }

    let title_value = document
        .borrow()
        .get_own("title")
        .map(|prop| prop.value.clone())
        .unwrap_or(Value::Undefined);
    if let Ok(title) = engine.vm_mut().to_string(&title_value) {
        if !title.is_empty() && title != initial_title(html) {
            rebuilt = apply_title(&rebuilt, &title);
        }
    }
    outcome.console = engine.take_output();
    if outcome.console.len() > MAX_CONSOLE_LINES {
        outcome.console.truncate(MAX_CONSOLE_LINES);
    }

    if !outcome.console.is_empty() || !outcome.errors.is_empty() {
        rebuilt.push_str("<hr><h2>脚本输出</h2>");
        if !outcome.console.is_empty() {
            rebuilt.push_str("<pre>");
            for line in &outcome.console {
                rebuilt.push_str(&escape(line));
                rebuilt.push('\n');
            }
            rebuilt.push_str("</pre>");
        }
        for error in &outcome.errors {
            rebuilt.push_str(&format!("<p>脚本错误：{}</p>", escape(error)));
        }
    }
    outcome.html = rebuilt;
    outcome
}

pub fn summary(outcome: &Outcome) -> String {
    if outcome.executed == 0 && outcome.errors.is_empty() {
        return String::new();
    }
    let mut note = format!(" · 脚本 {} 个", outcome.executed);
    if !outcome.console.is_empty() {
        note.push_str(&format!(" · 控制台 {} 行", outcome.console.len()));
    }
    if let Some(first) = outcome.errors.first() {
        let short: String = first.chars().take(80).collect();
        note.push_str(&format!(" · 脚本错误：{short}"));
    }
    note
}

fn document_write(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut text = String::new();
    for value in args {
        text.push_str(&vm.to_string(value)?);
    }
    push_write(this, text);
    Ok(Value::Undefined)
}

fn document_writeln(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut text = String::new();
    for value in args {
        text.push_str(&vm.to_string(value)?);
    }
    text.push('\n');
    push_write(this, text);
    Ok(Value::Undefined)
}

fn document_null(
    _vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Null)
}

fn empty_array(
    vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(vm.new_array(Vec::new()))
}

fn noop(
    _vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Undefined)
}

/// Creates a native function whose `this` is fixed to `bound`, which is how
/// the storage objects carry their own state without closures.
fn bound_native(
    vm: &Vm,
    name: &str,
    arity: u32,
    function: NativeFn,
    bound: &Value,
) -> Value {
    let obj = builtins::native_object(vm, name, arity, function);
    {
        let mut borrowed = obj.borrow_mut();
        if let ObjKind::Function(func) = &borrowed.kind {
            let mut updated = (**func).clone();
            updated.bound_this = Some(bound.clone());
            borrowed.kind = ObjKind::Function(Rc::new(updated));
        }
    }
    Value::Object(obj)
}

fn storage_key(key: &str) -> String {
    format!("v:{key}")
}

fn storage_get(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let key = vm.to_string(&args.first().cloned().unwrap_or(Value::Undefined))?;
    let stored = match this {
        Value::Object(storage) => storage
            .borrow()
            .get_own(&storage_key(&key))
            .map(|prop| prop.value.clone()),
        _ => None,
    };
    Ok(stored.unwrap_or(Value::Null))
}

fn storage_set(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let key = vm.to_string(&args.first().cloned().unwrap_or(Value::Undefined))?;
    let value = vm.to_string(&args.get(1).cloned().unwrap_or(Value::Undefined))?;
    if let Value::Object(storage) = this {
        storage
            .borrow_mut()
            .define_data(&storage_key(&key), Value::from_string(value));
    }
    Ok(Value::Undefined)
}

fn storage_remove(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let key = vm.to_string(&args.first().cloned().unwrap_or(Value::Undefined))?;
    if let Value::Object(storage) = this {
        storage.borrow_mut().remove(&storage_key(&key));
    }
    Ok(Value::Undefined)
}

fn storage_clear(
    _vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Value::Object(storage) = this {
        let mut borrowed = storage.borrow_mut();
        borrowed.props.retain(|prop| !prop.key.starts_with("v:"));
    }
    Ok(Value::Undefined)
}

fn push_write(this: &Value, text: String) {
    if let Value::Object(document) = this {
        let array = document
            .borrow()
            .get_own("__writes__")
            .map(|prop| prop.value.clone());
        if let Some(Value::Object(array)) = array {
            let mut borrowed = array.borrow_mut();
            if let Some(values) = borrowed.elements_mut() {
                values.push(Value::from_string(text));
            }
        }
    }
}

fn take_writes(document: &ObjRef) -> String {
    let array = document
        .borrow()
        .get_own("__writes__")
        .map(|prop| prop.value.clone());
    let mut out = String::new();
    if let Some(Value::Object(array)) = array {
        let mut borrowed = array.borrow_mut();
        if let Some(values) = borrowed.elements_mut() {
            for value in values.iter() {
                if let Value::Str(text) = value {
                    out.push_str(text);
                }
            }
            values.clear();
        }
    }
    out
}

fn find_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .find(|&index| haystack[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

fn initial_title(html: &str) -> String {
    let Some(start) = find_ignore_case(html, "<title") else {
        return String::new();
    };
    let Some(open) = html[start..].find('>') else {
        return String::new();
    };
    let content_start = start + open + 1;
    let Some(close) = find_ignore_case(&html[content_start..], "</title") else {
        return String::new();
    };
    html[content_start..content_start + close].trim().to_string()
}

fn apply_title(html: &str, title: &str) -> String {
    let escaped = escape(title);
    if let Some(start) = find_ignore_case(html, "<title") {
        if let Some(open) = html[start..].find('>') {
            let content_start = start + open + 1;
            if let Some(close) = find_ignore_case(&html[content_start..], "</title") {
                let mut out = String::with_capacity(html.len() + escaped.len());
                out.push_str(&html[..content_start]);
                out.push_str(&escaped);
                out.push_str(&html[content_start + close..]);
                return out;
            }
        }
    }
    format!("<title>{escaped}</title>{html}")
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            _ => out.push(character),
        }
    }
    out
}
