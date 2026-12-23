//! Runs a page's scripts against a live DOM and keeps the runtime for events.
//!
//! Every page gets a real DOM tree (`dom.rs` / `dom_api.rs`) and one shared
//! `vantheor_js::Engine`. Scripts execute in document order; the host surface
//! covers the DOM query/manipulation APIs, events, `document.write`,
//! `document.title`, `document.cookie`, `location`, `localStorage` /
//! `sessionStorage`, timers, `alert` and a synchronous `fetch` that shares the
//! session cookie jar with navigation. After the scripts run the tree is
//! serialized back to HTML for `vantheor_browser`, and the engine stays alive
//! in [`Runtime`] so the window can dispatch click/submit events without
//! reloading.

use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use vantheor_js::builtins;
use vantheor_js::value::{NativeFn, ObjKind, ObjRef, Value};
use vantheor_js::vm::Vm;
use vantheor_js::{Engine, JsError};

use vantheor_dom::api as dom_api;
use vantheor_dom::dom::*;

/// Largest script source accepted; bigger bundles are skipped rather than
/// stalling the synchronous navigation.
const MAX_SOURCE: usize = 256 * 1024;
/// Console lines kept for the page footer.
const MAX_CONSOLE_LINES: usize = 50;

pub struct SubmitRequest {
    pub action: String,
    pub method: String,
    pub body: String,
}

pub struct Runtime {
    pub engine: Engine,
    pub document: ObjRef,
    pub base_url: String,
    pub executed: usize,
    pub errors: Vec<String>,
    pub console: Vec<String>,
}

pub struct LinkClick {
    pub prevented: bool,
    pub dom_changed: bool,
    pub navigate: Option<String>,
}

pub struct FormSubmit {
    pub prevented: bool,
    pub dom_changed: bool,
    pub request: Option<SubmitRequest>,
}

pub struct Outcome {
    pub html: String,
    pub errors: Vec<String>,
    pub console: Vec<String>,
    pub executed: usize,
    pub runtime: Option<Runtime>,
    pub navigate: Option<String>,
    pub submit: Option<SubmitRequest>,
}

impl Outcome {
    pub fn summary(&self) -> String {
        if self.executed == 0 && self.errors.is_empty() {
            return String::new();
        }
        let mut note = format!(" · 脚本 {} 个", self.executed);
        if !self.console.is_empty() {
            note.push_str(&format!(" · 控制台 {} 行", self.console.len()));
        }
        if let Some(first) = self.errors.first() {
            let short: String = first.chars().take(80).collect();
            note.push_str(&format!(" · 脚本错误：{short}"));
        }
        note
    }
}

fn native(vm: &Vm, name: &str, arity: u32, function: NativeFn) -> Value {
    Value::Object(builtins::native_object(vm, name, arity, function))
}

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

fn this_obj(this: &Value) -> Option<ObjRef> {
    match this {
        Value::Object(obj) => Some(obj.clone()),
        _ => None,
    }
}

/// Creates a native function whose `this` is fixed to `bound`, which is how
/// document/window/storage methods carry their receiver without closures.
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
    Value::Object(obj)
}

fn accessor(vm: &Vm, target: &ObjRef, name: &str, getter: NativeFn, setter: Option<NativeFn>) {
    let get = native(vm, &format!("get {name}"), 0, getter);
    let set = setter.map(|function| native(vm, &format!("set {name}"), 1, function));
    target.borrow_mut().define(vantheor_js::value::Prop {
        key: name.to_string(),
        value: Value::Undefined,
        get: Some(get),
        set,
        writable: false,
        enumerable: false,
        configurable: true,
    });
}

pub fn run(html: &str, base_url: &str) -> Outcome {
    let mut engine = Engine::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0);
    engine.set_clock(Box::new(move || now));
    engine.set_step_limit(4_000_000);

    vantheor_dom::set_cookie_hooks(
        crate::session::document_cookie,
        crate::session::set_document_cookie,
    );
    let dom = dom_api::create(engine.vm_mut(), html, base_url);
    let document_value = Value::Object(dom.document.clone());
    dom_api::install_document_writers(engine.vm_mut(), &dom.document);
    engine.set_global("document", document_value.clone());

    let location = build_location(engine.vm(), &dom.document, base_url);
    engine.set_global("location", Value::Object(location));

    // `window` is the global object; listeners attach to the document so the
    // bubble path reaches them.
    if let Some(global) = engine.global("globalThis") {
        if let Value::Object(obj) = &global {
            let add = bound_native(
                engine.vm(),
                "addEventListener",
                2,
                dom_api::element_add_listener,
                &document_value,
            );
            obj.borrow_mut().define_method("addEventListener", add);
            let remove = bound_native(
                engine.vm(),
                "removeEventListener",
                2,
                dom_api::element_remove_listener,
                &document_value,
            );
            obj.borrow_mut().define_method("removeEventListener", remove);
            let dispatch = bound_native(
                engine.vm(),
                "dispatchEvent",
                1,
                dom_api::element_dispatch_event,
                &document_value,
            );
            obj.borrow_mut().define_method("dispatchEvent", dispatch);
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
            let method_value = bound_native(engine.vm(), method, arity, function, &storage_value);
            storage.borrow_mut().define_method(method, method_value);
        }
        engine.set_global(name, storage_value);
    }

    install_globals(engine.vm_mut(), &document_value, base_url);

    let mut errors: Vec<String> = Vec::new();
    let mut console: Vec<String> = Vec::new();
    let mut executed = 0usize;

    let scripts = find_by_tag(&dom.document, "script");
    for script in scripts {
        if let Some(kind) = get_attr(&script, "type") {
            let trimmed = kind.trim().to_ascii_lowercase();
            if trimmed == "module" {
                errors.push("跳过 type=\"module\" 脚本（不支持 ES 模块）".to_string());
                continue;
            }
            if !trimmed.is_empty()
                && !matches!(
                    trimmed.as_str(),
                    "text/javascript" | "application/javascript" | "text/ecmascript" | "application/ecmascript"
                )
            {
                continue;
            }
        }
        let (source, label) = if let Some(src) = get_attr(&script, "src").filter(|s| !s.trim().is_empty()) {
            let target = crate::fetch::resolve(base_url, &src);
            match crate::fetch::fetch_text(base_url, &target) {
                Ok((text, _)) => (text, target),
                Err(error) => {
                    errors.push(format!("脚本 {src} 加载失败：{error}"));
                    continue;
                }
            }
        } else {
            match hidden(&script, "__script_text__") {
                Some(Value::Str(text)) => (text.to_string(), format!("{base_url}#script{executed}")),
                _ => continue,
            }
        };
        if source.trim().is_empty() {
            continue;
        }
        if source.len() > MAX_SOURCE {
            errors.push(format!("脚本过大（{} 字节），已跳过", source.len()));
            continue;
        }
        set_hidden(&dom.document, HIDDEN_CURRENT_SCRIPT, Value::Object(script.clone()));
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

    let submit = dom_api::take_pending_submit(&dom.document)
        .map(|form| build_submission(&form, base_url));
    let navigate = if submit.is_some() {
        None
    } else {
        dom_api::take_pending_navigation(&dom.document)
    };

    let mut rebuilt = serialize(&dom.document);
    if !console.is_empty() || !errors.is_empty() {
        rebuilt.push_str("<hr><h2>脚本输出</h2>");
        if !console.is_empty() {
            rebuilt.push_str("<pre>");
            for line in &console {
                escape_html(line, &mut rebuilt);
                rebuilt.push('\n');
            }
            rebuilt.push_str("</pre>");
        }
        for error in &errors {
            rebuilt.push_str("<p>脚本错误：");
            escape_html(error, &mut rebuilt);
            rebuilt.push_str("</p>");
        }
    }
    Outcome {
        html: rebuilt,
        errors: errors.clone(),
        console: console.clone(),
        executed,
        runtime: Some(Runtime {
            engine,
            document: dom.document,
            base_url: base_url.to_string(),
            executed,
            errors,
            console,
        }),
        navigate,
        submit,
    }
}

fn escape_html(text: &str, out: &mut String) {
    for character in text.chars() {
        match character {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            _ => out.push(character),
        }
    }
}

fn install_globals(vm: &mut Vm, document: &Value, base_url: &str) {
    let fetch = bound_native(vm, "fetch", 2, js_fetch, document);
    engine_set(vm, "fetch", fetch);
    for (name, arity, function) in [
        ("setTimeout", 2u32, js_set_timeout as NativeFn),
        ("setInterval", 2, js_set_timeout),
        ("clearTimeout", 1, js_noop),
        ("clearInterval", 1, js_noop),
        ("alert", 1, js_alert),
        ("confirm", 1, js_confirm),
        ("prompt", 2, js_prompt),
    ] {
        let value = native(vm, name, arity, function);
        engine_set(vm, name, value);
    }
    let navigator = vm.new_object();
    {
        let mut borrowed = navigator.borrow_mut();
        borrowed.define_data("userAgent", Value::str("Mozilla/5.0 (Windows NT 10.0) Vantheor/1.0"));
        borrowed.define_data("language", Value::str("zh-CN"));
        borrowed.define_data("platform", Value::str("Win32"));
        borrowed.define_data("cookieEnabled", Value::Bool(true));
        borrowed.define_data("onLine", Value::Bool(true));
    }
    engine_set(vm, "navigator", Value::Object(navigator));
    engine_set(vm, "innerWidth", Value::Number(1024.0));
    engine_set(vm, "innerHeight", Value::Number(768.0));
    engine_set(vm, "devicePixelRatio", Value::Number(1.0));
    engine_set(vm, "origin", Value::from_string(origin_of(base_url)));
    let history = vm.new_object();
    for name in ["back", "forward", "go"] {
        let noop = native(vm, name, 1, js_noop);
        history.borrow_mut().define_method(name, noop);
    }
    engine_set(vm, "history", Value::Object(history));
}

fn engine_set(vm: &mut Vm, name: &str, value: Value) {
    vantheor_js::builtins::define_global(vm, name, value);
}

fn origin_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.split('/').next().unwrap_or(rest);
            format!("{scheme}://{authority}")
        }
        None => String::new(),
    }
}

fn build_location(vm: &Vm, document: &ObjRef, base_url: &str) -> ObjRef {
    let location = vm.new_object();
    set_hidden(&location, "__document__", Value::Object(document.clone()));
    set_hidden(&location, "__url__", Value::from_string(base_url.to_string()));
    accessor(vm, &location, "href", location_get_href, Some(location_set_href));
    accessor(vm, &location, "protocol", location_get_protocol, None);
    accessor(vm, &location, "host", location_get_host, None);
    accessor(vm, &location, "hostname", location_get_host, None);
    accessor(vm, &location, "pathname", location_get_pathname, None);
    accessor(vm, &location, "search", location_get_search, None);
    accessor(vm, &location, "hash", location_get_hash, None);
    for name in ["assign", "replace"] {
        let method = native(vm, name, 1, location_assign);
        location.borrow_mut().define_method(name, method);
    }
    let reload = native(vm, "reload", 0, js_noop);
    location.borrow_mut().define_method("reload", reload);
    location
}

fn location_base(this: &Value) -> (Option<ObjRef>, String) {
    let Some(location) = this_obj(this) else {
        return (None, String::new());
    };
    let document = hidden_object(&location, "__document__");
    let url = match hidden(&location, "__url__") {
        Some(Value::Str(url)) => url.to_string(),
        _ => String::new(),
    };
    (document, url)
}

fn location_get_href(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let (_, url) = location_base(this);
    Ok(Value::from_string(url))
}

fn location_set_href(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let (document, base) = location_base(this);
    let target = vm.to_string(&arg(args, 0))?;
    if let Some(document) = document {
        let resolved = crate::fetch::resolve(&base, &target);
        set_hidden(&document, HIDDEN_PENDING_NAV, Value::from_string(resolved));
    }
    Ok(Value::Undefined)
}

fn location_assign(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    location_set_href(vm, this, args, false)
}

fn location_get_protocol(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let (_, url) = location_base(this);
    let protocol = url
        .split_once("://")
        .map(|(scheme, _)| format!("{scheme}:"))
        .unwrap_or_default();
    Ok(Value::from_string(protocol))
}

fn location_get_host(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let (_, url) = location_base(this);
    let host = url
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or("").to_string())
        .unwrap_or_default();
    Ok(Value::from_string(host))
}

fn location_get_pathname(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let (_, url) = location_base(this);
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let path = rest
        .find('/')
        .map(|at| rest[at..].split('?').next().unwrap_or("/").split('#').next().unwrap_or("/"))
        .unwrap_or("/");
    Ok(Value::from_string(path.to_string()))
}

fn location_get_search(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let (_, url) = location_base(this);
    let search = url
        .split_once('?')
        .map(|(_, rest)| format!("?{}", rest.split('#').next().unwrap_or("")))
        .unwrap_or_default();
    Ok(Value::from_string(search))
}

fn location_get_hash(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let (_, url) = location_base(this);
    let hash = url
        .split_once('#')
        .map(|(_, rest)| format!("#{rest}"))
        .unwrap_or_default();
    Ok(Value::from_string(hash))
}

fn js_noop(_vm: &mut Vm, _this: &Value, _args: &[Value], _: bool) -> Result<Value, JsError> {
    Ok(Value::Undefined)
}

fn js_set_timeout(vm: &mut Vm, _this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if callback.is_callable() {
        let rest: Vec<Value> = args.iter().skip(2).cloned().collect();
        let _ = vm.call_value(&callback, Value::Undefined, &rest);
    }
    Ok(Value::Number(1.0))
}

fn js_alert(vm: &mut Vm, _this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let text = vm.to_string(&arg(args, 0))?;
    vm.output.push(format!("[alert] {text}"));
    Ok(Value::Undefined)
}

fn js_confirm(_vm: &mut Vm, _this: &Value, _args: &[Value], _: bool) -> Result<Value, JsError> {
    Ok(Value::Bool(true))
}

fn js_prompt(_vm: &mut Vm, _this: &Value, _args: &[Value], _: bool) -> Result<Value, JsError> {
    Ok(Value::Null)
}

fn js_fetch(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Err(vm.type_error("fetch 需要 document 上下文"));
    };
    let base = match hidden(&document, "__url__") {
        Some(Value::Str(url)) => url.to_string(),
        _ => String::new(),
    };
    let url = vm.to_string(&arg(args, 0))?;
    let target = crate::fetch::resolve(&base, &url);
    let mut method = "GET".to_string();
    let mut body = String::new();
    let mut content_type: Option<String> = None;
    if let Value::Object(options) = arg(args, 1) {
        if let Some(prop) = options.borrow().get_own("method") {
            method = vm.to_string(&prop.value)?.to_ascii_uppercase();
        }
        if let Some(prop) = options.borrow().get_own("body") {
            if !matches!(prop.value, Value::Undefined | Value::Null) {
                body = vm.to_string(&prop.value)?;
            }
        }
        if let Some(prop) = options.borrow().get_own("headers") {
            if let Value::Object(headers) = &prop.value {
                if let Some(header) = headers.borrow().get_own("Content-Type") {
                    content_type = Some(vm.to_string(&header.value)?);
                }
            }
        }
    }
    let promise = vm.new_promise();
    match crate::fetch::sync_request(&base, &target, &method, &body, content_type.as_deref()) {
        Ok((status, text)) => {
            let response = vm.new_object();
            let response_value = Value::Object(response.clone());
            set_hidden(&response, "__text__", Value::from_string(text));
            {
                let mut borrowed = response.borrow_mut();
                borrowed.define_data("ok", Value::Bool((200..300).contains(&status)));
                borrowed.define_data("status", Value::Number(status as f64));
                borrowed.define_data("statusText", Value::str(if (200..300).contains(&status) { "OK" } else { "Error" }));
                borrowed.define_data("url", Value::from_string(target.clone()));
                borrowed.define_data("redirected", Value::Bool(false));
            }
            for (name, arity, function) in [
                ("text", 0u32, response_text as NativeFn),
                ("json", 0, response_json),
            ] {
                let method_value = bound_native(vm, name, arity, function, &response_value);
                response.borrow_mut().define_method(name, method_value);
            }
            let _ = vm.resolve_promise(&promise, Value::Object(response));
        }
        Err(error) => {
            vm.reject_promise(&promise, Value::from_string(error));
        }
    }
    Ok(Value::Object(promise))
}

fn response_text(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let promise = vm.new_promise();
    let text = this_obj(this)
        .and_then(|response| match hidden(&response, "__text__") {
            Some(Value::Str(text)) => Some(text.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    let _ = vm.resolve_promise(&promise, Value::from_string(text));
    Ok(Value::Object(promise))
}

fn response_json(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let promise = vm.new_promise();
    let text = this_obj(this)
        .and_then(|response| match hidden(&response, "__text__") {
            Some(Value::Str(text)) => Some(text.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    let parsed = vm
        .eval_named("JSON.parse", "JSON.parse")
        .and_then(|parse| vm.call_value(&parse, Value::Undefined, &[Value::from_string(text)]));
    match parsed {
        Ok(value) => {
            let _ = vm.resolve_promise(&promise, value);
        }
        Err(error) => {
            vm.reject_promise(&promise, error.value);
        }
    }
    Ok(Value::Object(promise))
}

// ------------------------------------------------------------------- storage

fn storage_key(key: &str) -> String {
    format!("v:{key}")
}

fn storage_get(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let key = vm.to_string(&arg(args, 0))?;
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
    let key = vm.to_string(&arg(args, 0))?;
    let value = vm.to_string(&arg(args, 1))?;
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
    let key = vm.to_string(&arg(args, 0))?;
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

// ---------------------------------------------------------------- submission

fn encode_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn build_submission(form: &ObjRef, base_url: &str) -> SubmitRequest {
    let action_attr = get_attr(form, "action").unwrap_or_default();
    let action = if action_attr.trim().is_empty() {
        base_url.to_string()
    } else {
        crate::fetch::resolve(base_url, action_attr.trim())
    };
    let method_attr = get_attr(form, "method")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let method = if method_attr == "post" { "post" } else { "get" };
    let mut pairs: Vec<(String, String)> = Vec::new();
    collect_fields(form, &mut pairs);
    let body = pairs
        .iter()
        .map(|(key, value)| format!("{}={}", encode_component(key), encode_component(value)))
        .collect::<Vec<_>>()
        .join("&");
    SubmitRequest {
        action,
        method: method.to_string(),
        body,
    }
}

fn collect_fields(node: &ObjRef, out: &mut Vec<(String, String)>) {
    for child in children_of(node) {
        if !is_element(&child) {
            continue;
        }
        let tag = tag_of(&child).unwrap_or_default();
        match tag.as_str() {
            "input" => {
                let Some(name) = get_attr(&child, "name").filter(|name| !name.is_empty()) else {
                    continue;
                };
                if get_attr(&child, "disabled").is_some() {
                    continue;
                }
                let kind = get_attr(&child, "type")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if matches!(
                    kind.as_str(),
                    "submit" | "button" | "reset" | "image" | "file"
                ) {
                    continue;
                }
                if matches!(kind.as_str(), "checkbox" | "radio") {
                    let checked = matches!(
                        hidden(&child, HIDDEN_CHECKED),
                        Some(Value::Bool(true))
                    );
                    if checked {
                        let value = get_attr(&child, "value").unwrap_or_else(|| "on".to_string());
                        out.push((name, value));
                    }
                } else {
                    out.push((name, dom_api::input_value(&child)));
                }
            }
            "textarea" => {
                if let Some(name) = get_attr(&child, "name").filter(|name| !name.is_empty()) {
                    let value = match hidden(&child, HIDDEN_VALUE) {
                        Some(Value::Str(value)) => value.to_string(),
                        _ => text_content(&child),
                    };
                    out.push((name, value));
                }
            }
            "select" => {
                if let Some(name) = get_attr(&child, "name").filter(|name| !name.is_empty()) {
                    let options = find_by_tag(&child, "option");
                    let chosen = options
                        .iter()
                        .find(|option| get_attr(option, "selected").is_some())
                        .or(options.first());
                    if let Some(option) = chosen {
                        let value = get_attr(option, "value")
                            .unwrap_or_else(|| text_content(option));
                        out.push((name, value));
                    }
                }
            }
            "button" => {}
            _ => collect_fields(&child, out),
        }
    }
}

// ------------------------------------------------------------------ runtime

impl Runtime {
    pub fn serialize(&self) -> String {
        serialize(&self.document)
    }

    pub fn input_values(&self) -> Vec<String> {
        dom_api::input_values(&self.document)
    }

    pub fn image_sources(&self) -> Vec<String> {
        dom_api::image_sources(&self.document)
    }

    /// Copies the typed field values into the DOM so script handlers see them.
    pub fn sync_fields(&self, values: &[String]) {
        let inputs = dom_api::layout_inputs(&self.document);
        for (input, value) in inputs.iter().zip(values.iter()) {
            set_hidden(input, HIDDEN_VALUE, Value::from_string(value.clone()));
        }
    }

    pub fn take_navigation(&mut self) -> Option<String> {
        dom_api::take_pending_navigation(&self.document)
    }

    /// Dispatches a click event on the anchor pointing at `resolved`.
    pub fn click_link(&mut self, resolved: &str) -> LinkClick {
        let Some(anchor) = dom_api::find_anchor(&self.document, &self.base_url, resolved) else {
            return LinkClick {
                prevented: false,
                dom_changed: false,
                navigate: None,
            };
        };
        let before = self.serialize();
        let prevented = dispatch_event(self.engine.vm_mut(), &anchor, "click", true).unwrap_or(false);
        let navigate = self.take_navigation();
        let dom_changed = self.serialize() != before;
        LinkClick {
            prevented,
            dom_changed,
            navigate,
        }
    }

    /// Dispatches a `submit` event for the form owning field `input_index`.
    pub fn submit_field(&mut self, input_index: usize, fields: &[String]) -> FormSubmit {
        self.sync_fields(fields);
        let inputs = dom_api::layout_inputs(&self.document);
        let Some(input) = inputs.get(input_index).cloned() else {
            return FormSubmit {
                prevented: false,
                dom_changed: false,
                request: None,
            };
        };
        let form = enclosing_form(&input).unwrap_or_else(|| input.clone());
        let before = self.serialize();
        let prevented = dispatch_event(self.engine.vm_mut(), &form, "submit", true).unwrap_or(false);
        let pending = self.take_navigation();
        let dom_changed = self.serialize() != before;
        if prevented {
            return FormSubmit {
                prevented: true,
                dom_changed,
                request: None,
            };
        }
        if let Some(target) = pending {
            return FormSubmit {
                prevented: false,
                dom_changed,
                request: Some(SubmitRequest {
                    action: target,
                    method: "get".to_string(),
                    body: String::new(),
                }),
            };
        }
        let request = if tag_of(&form).as_deref() == Some("form") {
            Some(build_submission(&form, &self.base_url))
        } else {
            None
        };
        FormSubmit {
            prevented: false,
            dom_changed,
            request,
        }
    }

    /// Dispatches `submit` on a form chosen by the host (for `form.submit()`).
    pub fn submit_form(&mut self, form: &ObjRef) -> FormSubmit {
        let before = self.serialize();
        let prevented = dispatch_event(self.engine.vm_mut(), form, "submit", true).unwrap_or(false);
        let dom_changed = self.serialize() != before;
        if prevented {
            return FormSubmit {
                prevented: true,
                dom_changed,
                request: None,
            };
        }
        FormSubmit {
            prevented: false,
            dom_changed,
            request: Some(build_submission(form, &self.base_url)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORM_PAGE: &str = "<html><body>\
<h1 id='t'>old</h1>\
<p class='lead note'>text</p>\
<form action='/login' method='post'>\
<input name='user'><input name='pass' type='password'><button>Go</button>\
</form>\
<script>\
document.getElementById('t').textContent = 'new';\
document.querySelector('.lead.note').innerHTML = '<b>bold</b>';\
var items = document.querySelectorAll('input');\
document.querySelector('form').addEventListener('submit', function(e) {\
  if (document.querySelector('input[name=user]').value.length < 2) {\
    e.preventDefault();\
    document.getElementById('t').textContent = 'too short';\
  }\
});\
</script></body></html>";

    #[test]
    fn dom_queries_mutate_and_serialize() {
        let outcome = run(FORM_PAGE, "http://example.test/form");
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        assert!(outcome.html.contains("<h1 id=\"t\">new</h1>"));
        assert!(outcome.html.contains("<b>bold</b>"));
        assert!(outcome.html.contains("action=\"/login\""));
        assert_eq!(outcome.executed, 1);
    }

    #[test]
    fn submit_event_can_prevent_then_allow_post() {
        let mut outcome = run(FORM_PAGE, "http://example.test/form");
        let runtime = outcome.runtime.as_mut().expect("runtime");
        let blocked = runtime.submit_field(0, &["a".to_string(), String::new()]);
        assert!(blocked.prevented);
        assert!(blocked.dom_changed);
        assert!(blocked.request.is_none());
        assert!(runtime.serialize().contains("too short"));
        let allowed = runtime.submit_field(0, &["alice".to_string(), "pw".to_string()]);
        assert!(!allowed.prevented);
        let request = allowed.request.expect("request");
        assert_eq!(request.action, "http://example.test/login");
        assert_eq!(request.method, "post");
        assert_eq!(request.body, "user=alice&pass=pw");
    }

    #[test]
    fn link_click_prevent_default_and_navigation() {
        let html = "<html><body><a id='go' href='/next'>go</a>\
<a id='nav' href='/plain'>plain</a><script>\
document.getElementById('go').addEventListener('click', function(e) {\
  e.preventDefault();\
  document.body.appendChild(document.createElement('p')).textContent = 'blocked';\
});\
document.getElementById('nav').addEventListener('click', function() {\
  location.href = '/redirected';\
});\
</script></body></html>";
        let mut outcome = run(html, "http://example.test/start");
        assert!(outcome.errors.is_empty(), "errors: {:?}", outcome.errors);
        let runtime = outcome.runtime.as_mut().expect("runtime");
        let blocked = runtime.click_link("http://example.test/next");
        assert!(blocked.prevented);
        assert!(blocked.dom_changed);
        assert!(blocked.navigate.is_none());
        assert!(runtime.serialize().contains("blocked"));
        let redirected = runtime.click_link("http://example.test/plain");
        assert!(!redirected.prevented);
        assert_eq!(redirected.navigate.as_deref(), Some("http://example.test/redirected"));
    }
}
