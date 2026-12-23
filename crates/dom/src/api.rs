//! JavaScript bindings for the DOM tree in `dom.rs`.
//!
//! `document` and every element/text node are ordinary objects with a shared
//! prototype carrying the standard methods (`getElementById`, `querySelector`,
//! `appendChild`, `addEventListener`, `click`, `submit`, ...) and accessors
//! (`id`, `className`, `value`, `textContent`, `innerHTML`, `children`, ...).
//! Selector support covers the CSS subset pages actually use for forms and
//! menus: tag, `#id`, `.class`, `[attr]`, `[attr=value]`, `*`, descendant and
//! child combinators, and comma-separated groups.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use vantheor_js::builtins;
use vantheor_js::value::{NativeFn, ObjKind, ObjRef, Object, Value};
use vantheor_js::vm::Vm;
use vantheor_js::JsError;

use crate::dom::*;

pub struct Dom {
    pub document: ObjRef,
    pub proto: ObjRef,
    pub html: ObjRef,
    pub head: ObjRef,
    pub body: ObjRef,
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

fn element_this(vm: &mut Vm, this: &Value) -> Result<ObjRef, JsError> {
    match this_obj(this) {
        Some(obj) if is_element(&obj) => Ok(obj),
        _ => Err(vm.type_error("需要 DOM 元素接收者")),
    }
}

fn accessor(vm: &Vm, proto: &ObjRef, name: &str, getter: NativeFn, setter: Option<NativeFn>) {
    let get = Value::Object(builtins::native_object(
        vm,
        &format!("get {name}"),
        0,
        getter,
    ));
    let set = setter.map(|function| {
        Value::Object(builtins::native_object(
            vm,
            &format!("set {name}"),
            1,
            function,
        ))
    });
    proto.borrow_mut().define(vantheor_js::value::Prop {
        key: name.to_string(),
        value: Value::Undefined,
        get: Some(get),
        set,
        writable: false,
        enumerable: false,
        configurable: true,
    });
}

fn methods(vm: &Vm, target: &ObjRef, list: &[(&str, u32, NativeFn)]) {
    for (name, arity, function) in list {
        let value = native(vm, name, *arity, *function);
        target.borrow_mut().define_method(name, value);
    }
}

pub fn create(vm: &mut Vm, html: &str, base_url: &str) -> Dom {
    let event_proto = vm.new_object();
    methods(
        vm,
        &event_proto,
        &[
            ("preventDefault", 0, event_prevent_default as NativeFn),
            ("stopPropagation", 0, event_stop_propagation),
        ],
    );

    let proto = vm.new_object();
    methods(
        vm,
        &proto,
        &[
            ("getAttribute", 1, element_get_attribute as NativeFn),
            ("setAttribute", 2, element_set_attribute),
            ("removeAttribute", 1, element_remove_attribute),
            ("hasAttribute", 1, element_has_attribute),
            ("appendChild", 1, element_append_child),
            ("removeChild", 1, element_remove_child),
            ("insertBefore", 2, element_insert_before),
            ("addEventListener", 2, element_add_listener),
            ("removeEventListener", 2, element_remove_listener),
            ("dispatchEvent", 1, element_dispatch_event),
            ("click", 0, element_click),
            ("submit", 0, element_submit),
            ("focus", 0, element_noop),
            ("blur", 0, element_noop),
            ("querySelector", 1, element_query_selector),
            ("querySelectorAll", 1, element_query_selector_all),
            ("getElementsByTagName", 1, element_get_elements_by_tag),
            ("getElementsByClassName", 1, element_get_elements_by_class),
            ("getElementById", 1, element_get_element_by_id),
            ("contains", 1, element_contains),
        ],
    );
    crate::props::register_element_accessors(vm, &proto);

    let document = Rc::new(RefCell::new(Object::new(Some(
        vm.builtins.object_proto.clone(),
    ))));
    set_hidden(&document, HIDDEN_KIND, Value::str("document"));
    set_hidden(&document, HIDDEN_CHILDREN, vm.new_array(Vec::new()));
    set_hidden(&document, "__element_proto__", Value::Object(proto.clone()));
    set_hidden(&document, "__event_proto__", Value::Object(event_proto));
    set_hidden(&document, "__url__", Value::from_string(base_url.to_string()));
    set_hidden(&document, HIDDEN_LISTENERS, Value::Object(vm.new_object()));
    methods(
        vm,
        &document,
        &[
            ("getElementById", 1, document_get_element_by_id as NativeFn),
            ("querySelector", 1, document_query_selector),
            ("querySelectorAll", 1, document_query_selector_all),
            ("getElementsByTagName", 1, document_get_elements_by_tag),
            ("getElementsByClassName", 1, document_get_elements_by_class),
            ("createElement", 1, document_create_element),
            ("createTextNode", 1, document_create_text_node),
            ("addEventListener", 2, element_add_listener),
            ("removeEventListener", 2, element_remove_listener),
            ("dispatchEvent", 1, element_dispatch_event),
        ],
    );
    crate::props::register_document_accessors(vm, &document);

    // Parse the source into a temporary container, then normalise the tree so
    // it always has html, head and body elements.
    let holder = vm.new_object();
    set_hidden(&holder, HIDDEN_CHILDREN, vm.new_array(Vec::new()));
    set_hidden(&holder, HIDDEN_OWNER, Value::Object(document.clone()));
    parse_into(vm, &document, &proto, &holder, html);
    let nodes = children_of(&holder);
    let html_element = nodes
        .iter()
        .find(|node| tag_of(node).as_deref() == Some("html"))
        .cloned();
    let html_element = match html_element {
        Some(element) => {
            detach(&element);
            element
        }
        None => {
            let element = make_element(vm, &document, &proto, "html", &[]);
            let body = make_element(vm, &document, &proto, "body", &[]);
            for node in nodes {
                append_child(&body, &node);
            }
            append_child(&element, &body);
            element
        }
    };
    let head_element = match children_of(&html_element)
        .into_iter()
        .find(|node| tag_of(node).as_deref() == Some("head"))
    {
        Some(head) => head,
        None => {
            let head = make_element(vm, &document, &proto, "head", &[]);
            let first = children_of(&html_element).into_iter().next();
            insert_before(&html_element, &head, first.as_ref());
            head
        }
    };
    let body_element = match children_of(&html_element)
        .into_iter()
        .find(|node| tag_of(node).as_deref() == Some("body"))
    {
        Some(body) => body,
        None => {
            let body = make_element(vm, &document, &proto, "body", &[]);
            let others: Vec<ObjRef> = children_of(&html_element)
                .into_iter()
                .filter(|node| !Rc::ptr_eq(node, &head_element))
                .collect();
            for node in others {
                detach(&node);
                append_child(&body, &node);
            }
            append_child(&html_element, &body);
            body
        }
    };
    append_child(&document, &html_element);
    set_hidden(&document, "__html__", Value::Object(html_element.clone()));
    set_hidden(&document, "__head__", Value::Object(head_element.clone()));
    set_hidden(&document, "__body__", Value::Object(body_element.clone()));
    Dom {
        document,
        proto,
        html: html_element,
        head: head_element,
        body: body_element,
    }
}

/// The `<input>` elements the layout engine renders as text fields, in
/// document order (hidden/submit/button/checkbox/radio/file inputs are left
/// out of the page text and handled purely through the DOM).
pub fn layout_inputs(document: &ObjRef) -> Vec<ObjRef> {
    find_by_tag(document, "input")
        .into_iter()
        .filter(|input| {
            let kind = get_attr(input, "type").unwrap_or_default().to_ascii_lowercase();
            !matches!(
                kind.as_str(),
                "hidden" | "submit" | "button" | "reset" | "checkbox" | "radio" | "file" | "image"
            )
        })
        .collect()
}

pub fn input_values(document: &ObjRef) -> Vec<String> {
    layout_inputs(document)
        .into_iter()
        .map(|input| input_value(&input))
        .collect()
}

pub fn input_value(input: &ObjRef) -> String {
    if let Some(Value::Str(value)) = hidden(input, HIDDEN_VALUE) {
        return value.to_string();
    }
    get_attr(input, "value").unwrap_or_default()
}

/// Raw `src` attributes of every `<img>` in document order.
pub fn image_sources(document: &ObjRef) -> Vec<String> {
    find_by_tag(document, "img")
        .into_iter()
        .filter_map(|image| get_attr(&image, "src"))
        .filter(|src| !src.trim().is_empty())
        .collect()
}

/// First anchor whose resolved href equals `resolved`.
pub fn find_anchor(document: &ObjRef, base: &str, resolved: &str) -> Option<ObjRef> {
    for anchor in find_by_tag(document, "a") {
        if let Some(href) = get_attr(&anchor, "href") {
            if crate::resolve(base, &href) == resolved {
                return Some(anchor);
            }
        }
    }
    None
}

pub fn take_pending_submit(document: &ObjRef) -> Option<ObjRef> {
    let value = hidden(document, HIDDEN_PENDING_SUBMIT)?;
    set_hidden(document, HIDDEN_PENDING_SUBMIT, Value::Null);
    match value {
        Value::Object(obj) if is_element(&obj) => Some(obj),
        _ => None,
    }
}

pub fn take_pending_navigation(document: &ObjRef) -> Option<String> {
    match hidden(document, HIDDEN_PENDING_NAV) {
        Some(Value::Str(url)) => {
            set_hidden(document, HIDDEN_PENDING_NAV, Value::Null);
            if url.is_empty() {
                None
            } else {
                Some(url.to_string())
            }
        }
        _ => None,
    }
}

pub fn pending_navigation(document: &ObjRef) -> Option<String> {
    match hidden(document, HIDDEN_PENDING_NAV) {
        Some(Value::Str(url)) if !url.is_empty() => Some(url.to_string()),
        _ => None,
    }
}

fn event_prevent_default(
    _vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Some(event) = this_obj(this) {
        event
            .borrow_mut()
            .define_data("defaultPrevented", Value::Bool(true));
    }
    Ok(Value::Undefined)
}

fn event_stop_propagation(
    _vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Some(event) = this_obj(this) {
        set_hidden(&event, "__stopped__", Value::Bool(true));
    }
    Ok(Value::Undefined)
}

// --------------------------------------------------------------- attributes

fn element_get_attribute(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let name = vm.to_string(&arg(args, 0))?.to_ascii_lowercase();
    Ok(match get_attr(&element, &name) {
        Some(value) => Value::from_string(value),
        None => Value::Null,
    })
}

fn element_set_attribute(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let name = vm.to_string(&arg(args, 0))?.to_ascii_lowercase();
    let value = vm.to_string(&arg(args, 1))?;
    set_attr(&element, &name, &value);
    Ok(Value::Undefined)
}

fn element_remove_attribute(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let name = vm.to_string(&arg(args, 0))?.to_ascii_lowercase();
    remove_attr(&element, &name);
    Ok(Value::Undefined)
}

fn element_has_attribute(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let name = vm.to_string(&arg(args, 0))?.to_ascii_lowercase();
    Ok(Value::Bool(get_attr(&element, &name).is_some()))
}

// ------------------------------------------------------------------- tree

fn element_append_child(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let parent = element_this(vm, this)?;
    let child = match arg(args, 0) {
        Value::Object(obj) if is_element(&obj) || is_text(&obj) => obj,
        _ => return Err(vm.type_error("appendChild 需要节点")),
    };
    append_child(&parent, &child);
    Ok(Value::Object(child))
}

fn element_remove_child(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let parent = element_this(vm, this)?;
    let child = match arg(args, 0) {
        Value::Object(obj) => obj,
        _ => return Err(vm.type_error("removeChild 需要节点")),
    };
    if remove_child(&parent, &child) {
        Ok(Value::Object(child))
    } else {
        Err(vm.type_error("removeChild: 节点不是子节点"))
    }
}

fn element_insert_before(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let parent = element_this(vm, this)?;
    let child = match arg(args, 0) {
        Value::Object(obj) if is_element(&obj) || is_text(&obj) => obj,
        _ => return Err(vm.type_error("insertBefore 需要节点")),
    };
    let reference = match arg(args, 1) {
        Value::Object(obj) if is_element(&obj) || is_text(&obj) => Some(obj),
        _ => None,
    };
    insert_before(&parent, &child, reference.as_ref());
    Ok(Value::Object(child))
}

fn element_contains(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let target = match arg(args, 0) {
        Value::Object(obj) => obj,
        _ => return Ok(Value::Bool(false)),
    };
    let mut cursor = Some(target);
    let mut guard = 0;
    while let Some(node) = cursor {
        if Rc::ptr_eq(&node, &element) {
            return Ok(Value::Bool(true));
        }
        guard += 1;
        if guard > 10_000 {
            break;
        }
        cursor = parent_of(&node);
    }
    Ok(Value::Bool(false))
}

// ---------------------------------------------------------------- listeners

pub fn element_add_listener(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let kind = vm.to_string(&arg(args, 0))?;
    let handler = arg(args, 1);
    if !handler.is_callable() {
        return Ok(Value::Undefined);
    }
    if let Some(array) = listener_array(vm, &node, &kind, true) {
        if let ObjKind::Array(values) = &mut array.borrow_mut().kind {
            values.push(handler);
        }
    }
    Ok(Value::Undefined)
}

pub fn element_remove_listener(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let kind = vm.to_string(&arg(args, 0))?;
    let handler = arg(args, 1);
    if let Some(array) = listener_array(vm, &node, &kind, false) {
        if let ObjKind::Array(values) = &mut array.borrow_mut().kind {
            values.retain(|value| !value.strict_eq(&handler));
        }
    }
    Ok(Value::Undefined)
}

pub fn element_dispatch_event(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(Value::Bool(true));
    };
    let event = match arg(args, 0) {
        Value::Object(obj) => obj,
        _ => return Ok(Value::Bool(true)),
    };
    let kind = match hidden(&event, "type") {
        Some(Value::Str(kind)) => kind.to_string(),
        _ => match event.borrow().get_own("type") {
            Some(prop) => match &prop.value {
                Value::Str(kind) => kind.to_string(),
                _ => String::new(),
            },
            None => String::new(),
        },
    };
    if kind.is_empty() {
        return Ok(Value::Bool(true));
    }
    let prevented = dispatch_existing_event(vm, &node, &event, &kind, true)?;
    Ok(Value::Bool(!prevented))
}

/// Dispatches a caller-built event object through the bubble path.
pub fn dispatch_existing_event(
    vm: &mut Vm,
    target: &ObjRef,
    event: &ObjRef,
    kind: &str,
    bubbles: bool,
) -> Result<bool, JsError> {
    let event_value = Value::Object(event.clone());
    let document = owner_document(target);
    let mut current = Some(target.clone());
    let mut guard = 0usize;
    while let Some(node) = current {
        guard += 1;
        if guard > 64 {
            break;
        }
        event
            .borrow_mut()
            .define_data("currentTarget", Value::Object(node.clone()));
        let attr_name = format!("on{kind}");
        if let Some(source) = get_attr(&node, &attr_name) {
            let wrapped = format!("(function(event) {{ {source} }})");
            if let Ok(function) = vm.eval_named(&wrapped, &attr_name) {
                let _ = vm.call_value(&function, Value::Object(node.clone()), &[event_value.clone()]);
            }
        }
        if let Some(array) = listener_array(vm, &node, kind, false) {
            let handlers: Vec<Value> = {
                let borrowed = array.borrow();
                match &borrowed.kind {
                    ObjKind::Array(values) => values.clone(),
                    _ => Vec::new(),
                }
            };
            for handler in handlers {
                if handler.is_callable() {
                    let _ = vm.call_value(&handler, Value::Object(node.clone()), &[event_value.clone()]);
                }
            }
        }
        let stopped = matches!(hidden(event, "__stopped__"), Some(Value::Bool(true)));
        if stopped || !bubbles {
            break;
        }
        current = parent_of(&node).or_else(|| document.clone().filter(|doc| !Rc::ptr_eq(doc, &node)));
    }
    Ok(matches!(
        hidden(event, "defaultPrevented"),
        Some(Value::Bool(true))
    ))
}

fn element_click(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let prevented = dispatch_event(vm, &element, "click", true)?;
    if !prevented {
        if let Some(document) = owner_document(&element) {
            let tag = tag_of(&element).unwrap_or_default();
            if tag == "a" {
                if let Some(href) = get_attr(&element, "href") {
                    let base = match hidden(&document, "__url__") {
                        Some(Value::Str(url)) => url.to_string(),
                        _ => String::new(),
                    };
                    let target = crate::resolve(&base, &href);
                    if target != base {
                        set_hidden(
                            &document,
                            HIDDEN_PENDING_NAV,
                            Value::from_string(target),
                        );
                    }
                }
            } else if tag == "button" || (tag == "input" && get_attr(&element, "type").as_deref() == Some("submit")) {
                if let Some(form) = enclosing_form(&element) {
                    set_hidden(
                        &document,
                        HIDDEN_PENDING_SUBMIT,
                        Value::Object(form),
                    );
                }
            }
        }
    }
    Ok(Value::Undefined)
}

fn element_submit(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    if let Some(document) = owner_document(&element) {
        let form = if tag_of(&element).as_deref() == Some("form") {
            element
        } else {
            enclosing_form(&element).unwrap_or(element)
        };
        set_hidden(&document, HIDDEN_PENDING_SUBMIT, Value::Object(form));
    }
    Ok(Value::Undefined)
}

fn element_noop(
    _vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Undefined)
}

// ------------------------------------------------------------------ queries

fn element_query_selector(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let selector = vm.to_string(&arg(args, 0))?;
    Ok(match query_one(&element, &selector) {
        Some(node) => Value::Object(node),
        None => Value::Null,
    })
}

fn element_query_selector_all(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let selector = vm.to_string(&arg(args, 0))?;
    let nodes = query_all(&element, &selector);
    Ok(vm.new_array(nodes.into_iter().map(Value::Object).collect()))
}

fn element_get_elements_by_tag(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let tag = vm.to_string(&arg(args, 0))?.to_ascii_lowercase();
    let nodes: Vec<Value> = find_by_tag(&element, &tag)
        .into_iter()
        .filter(|node| !Rc::ptr_eq(node, &element))
        .map(Value::Object)
        .collect();
    Ok(vm.new_array(nodes))
}

fn element_get_elements_by_class(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let class_name = vm.to_string(&arg(args, 0))?;
    let nodes: Vec<Value> = find_by_class(&element, &class_name)
        .into_iter()
        .filter(|node| !Rc::ptr_eq(node, &element))
        .map(Value::Object)
        .collect();
    Ok(vm.new_array(nodes))
}

fn element_get_element_by_id(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let id = vm.to_string(&arg(args, 0))?;
    Ok(match find_by_id(&element, &id) {
        Some(node) => Value::Object(node),
        None => Value::Null,
    })
}

// ----------------------------------------------------------------- document

fn document_get_element_by_id(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Ok(Value::Null);
    };
    let id = vm.to_string(&arg(args, 0))?;
    Ok(match find_by_id(&document, &id) {
        Some(node) => Value::Object(node),
        None => Value::Null,
    })
}

fn document_query_selector(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Ok(Value::Null);
    };
    let selector = vm.to_string(&arg(args, 0))?;
    Ok(match query_one(&document, &selector) {
        Some(node) => Value::Object(node),
        None => Value::Null,
    })
}

fn document_query_selector_all(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Ok(vm.new_array(Vec::new()));
    };
    let selector = vm.to_string(&arg(args, 0))?;
    let nodes = query_all(&document, &selector);
    Ok(vm.new_array(nodes.into_iter().map(Value::Object).collect()))
}

fn document_get_elements_by_tag(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Ok(vm.new_array(Vec::new()));
    };
    let tag = vm.to_string(&arg(args, 0))?.to_ascii_lowercase();
    let nodes: Vec<Value> = find_by_tag(&document, &tag)
        .into_iter()
        .map(Value::Object)
        .collect();
    Ok(vm.new_array(nodes))
}

fn document_get_elements_by_class(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Ok(vm.new_array(Vec::new()));
    };
    let class_name = vm.to_string(&arg(args, 0))?;
    let nodes: Vec<Value> = find_by_class(&document, &class_name)
        .into_iter()
        .map(Value::Object)
        .collect();
    Ok(vm.new_array(nodes))
}

fn document_create_element(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Err(vm.type_error("createElement 需要 document 接收者"));
    };
    let tag = vm.to_string(&arg(args, 0))?.to_ascii_lowercase();
    let proto = hidden_object(&document, "__element_proto__")
        .unwrap_or_else(|| vm.new_object());
    let element = make_element(vm, &document, &proto, &tag, &[]);
    Ok(Value::Object(element))
}

fn document_create_text_node(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Err(vm.type_error("createTextNode 需要 document 接收者"));
    };
    let text = vm.to_string(&arg(args, 0))?;
    let node = make_text(vm, &document, &text);
    Ok(Value::Object(node))
}

// ------------------------------------------------------------ document.write

/// Installs `document.write` / `document.writeln`. Output is parsed as a
/// fragment and inserted where the currently executing script element stands,
/// or appended to `<body>` when no script is running.
pub fn install_document_writers(vm: &mut Vm, document: &ObjRef) {
    for (name, arity, function) in [
        ("write", 1u32, document_write as NativeFn),
        ("writeln", 1, document_writeln),
    ] {
        let method = native(vm, name, arity, function);
        document.borrow_mut().define_method(name, method);
    }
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
    write_into_document(vm, this, &text);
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
    write_into_document(vm, this, &text);
    Ok(Value::Undefined)
}

fn write_into_document(vm: &mut Vm, this: &Value, html: &str) {
    let Some(document) = this_obj(this) else {
        return;
    };
    let Some(proto) = hidden_object(&document, "__element_proto__") else {
        return;
    };
    let current_script = hidden_object(&document, HIDDEN_CURRENT_SCRIPT);
    if let Some(script) = current_script {
        if let Some(parent) = parent_of(&script) {
            let holder = vm.new_object();
            set_hidden(&holder, HIDDEN_CHILDREN, vm.new_array(Vec::new()));
            set_hidden(&holder, HIDDEN_OWNER, Value::Object(document.clone()));
            parse_into(vm, &document, &proto, &holder, html);
            for node in children_of(&holder) {
                insert_before(&parent, &node, Some(&script));
            }
            return;
        }
    }
    if let Some(body) = hidden_object(&document, "__body__") {
        parse_into(vm, &document, &proto, &body, html);
    }
}
