//! Property accessors (`id`, `className`, `value`, `textContent`, `innerHTML`,
//! `children`, `document.title`, `document.cookie`, ...) for the DOM objects.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use vantheor_js::builtins;
use vantheor_js::value::{NativeFn, ObjKind, ObjRef, Value};
use vantheor_js::vm::Vm;
use vantheor_js::JsError;

use crate::dom::*;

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

fn accessor(vm: &Vm, target: &ObjRef, name: &str, getter: NativeFn, setter: Option<NativeFn>) {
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

pub fn register_element_accessors(vm: &Vm, proto: &ObjRef) {
    accessor(vm, proto, "id", get_id, Some(set_id));
    accessor(vm, proto, "className", get_class, Some(set_class));
    accessor(vm, proto, "name", get_name, Some(set_name));
    accessor(vm, proto, "type", get_type, Some(set_type));
    accessor(vm, proto, "href", get_href, Some(set_href));
    accessor(vm, proto, "src", get_src, Some(set_src));
    accessor(vm, proto, "placeholder", get_placeholder, Some(set_placeholder));
    accessor(vm, proto, "action", get_action, Some(set_action));
    accessor(vm, proto, "method", get_method, Some(set_method));
    accessor(vm, proto, "title", get_title, Some(set_title));
    accessor(vm, proto, "value", get_value, Some(set_value));
    accessor(vm, proto, "checked", get_checked, Some(set_checked));
    accessor(vm, proto, "textContent", get_text_content, Some(set_text_content_prop));
    accessor(vm, proto, "innerText", get_text_content, Some(set_text_content_prop));
    accessor(vm, proto, "innerHTML", get_inner_html, Some(set_inner_html));
    accessor(vm, proto, "tagName", get_tag_name, None);
    accessor(vm, proto, "nodeName", get_tag_name, None);
    accessor(vm, proto, "nodeType", get_node_type, None);
    accessor(vm, proto, "children", get_children, None);
    accessor(vm, proto, "childNodes", get_child_nodes, None);
    accessor(vm, proto, "parentNode", get_parent, None);
    accessor(vm, proto, "parentElement", get_parent, None);
    accessor(vm, proto, "firstChild", get_first_child, None);
    accessor(vm, proto, "lastChild", get_last_child, None);
    accessor(vm, proto, "firstElementChild", get_first_element_child, None);
    accessor(vm, proto, "lastElementChild", get_last_element_child, None);
    accessor(vm, proto, "style", get_style, None);
    accessor(vm, proto, "classList", get_class_list, None);
    accessor(vm, proto, "dataset", get_style, None);
    accessor(vm, proto, "offsetWidth", get_zero, None);
    accessor(vm, proto, "offsetHeight", get_zero, None);
}

pub fn register_document_accessors(vm: &Vm, document: &ObjRef) {
    accessor(vm, document, "title", doc_get_title, Some(doc_set_title));
    accessor(vm, document, "body", doc_get_body, None);
    accessor(vm, document, "head", doc_get_head, None);
    accessor(vm, document, "documentElement", doc_get_html, None);
    accessor(vm, document, "URL", doc_get_url, None);
    accessor(vm, document, "readyState", doc_get_ready_state, None);
    accessor(vm, document, "cookie", doc_get_cookie, Some(doc_set_cookie));
    accessor(vm, document, "nodeType", get_document_node_type, None);
    accessor(vm, document, "activeElement", doc_get_body, None);
}

fn get_zero(
    _vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Number(0.0))
}

// ---------------------------------------------------------------- attributes

fn attr_getter(vm: &mut Vm, this: &Value, name: &str) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    Ok(match get_attr(&element, name) {
        Some(value) => Value::from_string(value),
        None => Value::from_string(String::new()),
    })
}

fn attr_setter(vm: &mut Vm, this: &Value, name: &str, value: Value) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let text = vm.to_string(&value)?;
    set_attr(&element, name, &text);
    Ok(Value::Undefined)
}

fn get_id(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    attr_getter(vm, this, "id")
}
fn set_id(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "id", arg(args, 0))
}
fn get_class(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    attr_getter(vm, this, "class")
}
fn set_class(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "class", arg(args, 0))
}
fn get_name(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    attr_getter(vm, this, "name")
}
fn set_name(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "name", arg(args, 0))
}
fn get_type(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    Ok(Value::from_string(
        get_attr(&element, "type").unwrap_or_else(|| "text".to_string()),
    ))
}
fn set_type(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "type", arg(args, 0))
}
fn get_href(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let raw = get_attr(&element, "href").unwrap_or_default();
    let base = owner_document(&element)
        .and_then(|doc| match hidden(&doc, "__url__") {
            Some(Value::Str(url)) => Some(url.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    if raw.is_empty() {
        Ok(Value::from_string(String::new()))
    } else {
        Ok(Value::from_string(crate::resolve(&base, &raw)))
    }
}
fn set_href(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "href", arg(args, 0))
}
fn get_src(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    attr_getter(vm, this, "src")
}
fn set_src(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "src", arg(args, 0))
}
fn get_placeholder(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    attr_getter(vm, this, "placeholder")
}
fn set_placeholder(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "placeholder", arg(args, 0))
}
fn get_action(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    attr_getter(vm, this, "action")
}
fn set_action(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "action", arg(args, 0))
}
fn get_method(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    Ok(Value::from_string(
        get_attr(&element, "method")
            .unwrap_or_else(|| "get".to_string())
            .to_ascii_lowercase(),
    ))
}
fn set_method(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "method", arg(args, 0))
}
fn get_title(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    attr_getter(vm, this, "title")
}
fn set_title(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    attr_setter(vm, this, "title", arg(args, 0))
}

fn get_value(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    Ok(Value::from_string(crate::api::input_value(&element)))
}

fn set_value(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let text = vm.to_string(&arg(args, 0))?;
    set_hidden(&element, HIDDEN_VALUE, Value::from_string(text.clone()));
    if let Some(attrs) = hidden_object(&element, HIDDEN_ATTRS) {
        attrs.borrow_mut().define_data("value", Value::from_string(text));
    }
    Ok(Value::Undefined)
}

fn get_checked(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    Ok(Value::Bool(matches!(
        hidden(&element, HIDDEN_CHECKED),
        Some(Value::Bool(true))
    )))
}

fn set_checked(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    set_hidden(&element, HIDDEN_CHECKED, Value::Bool(arg(args, 0).truthy()));
    Ok(Value::Undefined)
}

fn get_text_content(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(Value::from_string(String::new()));
    };
    let _ = vm;
    Ok(Value::from_string(text_content(&node)))
}

fn set_text_content_prop(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let text = vm.to_string(&arg(args, 0))?;
    set_text_content(vm, &node, &text);
    Ok(Value::Undefined)
}

fn get_inner_html(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(Value::from_string(String::new()));
    };
    let _ = vm;
    let mut out = String::new();
    for child in children_of(&node) {
        out.push_str(&serialize_node_text(&child));
    }
    Ok(Value::from_string(out))
}

fn serialize_node_text(node: &ObjRef) -> String {
    let mut out = String::new();
    if is_text(node) {
        if let Some(text) = text_of(node) {
            out.push_str(&text);
        }
        return out;
    }
    // Reuse the document serializer by serializing a detached wrapper.
    let tag = tag_of(node).unwrap_or_default();
    if tag.is_empty() {
        return out;
    }
    out.push('<');
    out.push_str(&tag);
    for (key, value) in attrs_of(node) {
        out.push(' ');
        out.push_str(&key);
        out.push_str("=\"");
        escape_attr(&value, &mut out);
        out.push('"');
    }
    out.push('>');
    if is_void_tag(&tag) {
        return out;
    }
    for child in children_of(node) {
        out.push_str(&serialize_node_text(&child));
    }
    out.push_str("</");
    out.push_str(&tag);
    out.push('>');
    out
}

fn set_inner_html(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let html = vm.to_string(&arg(args, 0))?;
    for child in children_of(&element) {
        detach(&child);
    }
    if let Some(array) = hidden_object(&element, HIDDEN_CHILDREN) {
        if let ObjKind::Array(values) = &mut array.borrow_mut().kind {
            values.clear();
        }
    }
    if let Some(document) = owner_document(&element) {
        if let Some(proto) = hidden_object(&document, "__element_proto__") {
            parse_into(vm, &document, &proto, &element, &html);
        }
    }
    Ok(Value::Undefined)
}

fn get_tag_name(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    Ok(Value::from_string(
        tag_of(&element).unwrap_or_default().to_ascii_uppercase(),
    ))
}

fn get_node_type(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    if let Some(node) = this_obj(this) {
        if is_element(&node) {
            return Ok(Value::Number(1.0));
        }
        if is_text(&node) {
            return Ok(Value::Number(3.0));
        }
    }
    Ok(Value::Number(0.0))
}

fn get_children(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(vm.new_array(Vec::new()));
    };
    let values: Vec<Value> = children_of(&node)
        .into_iter()
        .filter(is_element)
        .map(Value::Object)
        .collect();
    Ok(vm.new_array(values))
}

fn get_child_nodes(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(vm.new_array(Vec::new()));
    };
    let values: Vec<Value> = children_of(&node).into_iter().map(Value::Object).collect();
    Ok(vm.new_array(values))
}

fn get_parent(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(node) = this_obj(this) else {
        return Ok(Value::Null);
    };
    Ok(match parent_of(&node) {
        Some(parent) if kind_of(&parent) != "document" => Value::Object(parent),
        _ => Value::Null,
    })
}

fn get_first_child(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(node) = this_obj(this) else {
        return Ok(Value::Null);
    };
    Ok(match children_of(&node).into_iter().next() {
        Some(child) => Value::Object(child),
        None => Value::Null,
    })
}

fn get_last_child(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(node) = this_obj(this) else {
        return Ok(Value::Null);
    };
    Ok(match children_of(&node).into_iter().last() {
        Some(child) => Value::Object(child),
        None => Value::Null,
    })
}

fn get_first_element_child(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(node) = this_obj(this) else {
        return Ok(Value::Null);
    };
    Ok(match children_of(&node).into_iter().find(is_element) {
        Some(child) => Value::Object(child),
        None => Value::Null,
    })
}

fn get_last_element_child(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(node) = this_obj(this) else {
        return Ok(Value::Null);
    };
    Ok(match children_of(&node).into_iter().filter(is_element).last() {
        Some(child) => Value::Object(child),
        None => Value::Null,
    })
}

fn get_style(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(node) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    if let Some(style) = hidden_object(&node, HIDDEN_STYLE) {
        return Ok(Value::Object(style));
    }
    let style = vm.new_object();
    let style_value = Value::Object(style.clone());
    for (name, arity, function) in [
        ("setProperty", 2u32, style_set_property as NativeFn),
        ("removeProperty", 1, style_remove_property),
    ] {
        let method = Value::Object(builtins::native_object(vm, name, arity, function));
        style.borrow_mut().define_method(name, method);
    }
    let _ = style_value;
    set_hidden(&node, HIDDEN_STYLE, Value::Object(style.clone()));
    Ok(Value::Object(style))
}

fn style_set_property(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _: bool,
) -> Result<Value, JsError> {
    let Some(style) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let name = vm.to_string(&arg(args, 0))?;
    let value = vm.to_string(&arg(args, 1))?;
    style.borrow_mut().define_data(&name, Value::from_string(value));
    Ok(Value::Undefined)
}

fn style_remove_property(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _: bool,
) -> Result<Value, JsError> {
    let Some(style) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let name = vm.to_string(&arg(args, 0))?;
    style.borrow_mut().remove(&name);
    Ok(Value::Undefined)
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
    Value::Object(obj)
}

fn get_class_list(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let element = element_this(vm, this)?;
    let list = vm.new_object();
    let element_value = Value::Object(element.clone());
    for (name, arity, function) in [
        ("add", 1u32, classlist_add as NativeFn),
        ("remove", 1, classlist_remove),
        ("contains", 1, classlist_contains),
        ("toggle", 1, classlist_toggle),
    ] {
        let method = bound_native(vm, name, arity, function, &element_value);
        list.borrow_mut().define_method(name, method);
    }
    Ok(Value::Object(list))
}

fn classlist_words(element: &ObjRef) -> Vec<String> {
    get_attr(element, "class")
        .unwrap_or_default()
        .split_whitespace()
        .map(|word| word.to_string())
        .collect()
}

fn classlist_save(element: &ObjRef, words: &[String]) {
    set_attr(element, "class", &words.join(" "));
}

fn classlist_add(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(element) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let word = vm.to_string(&arg(args, 0))?;
    let mut words = classlist_words(&element);
    if !words.contains(&word) {
        words.push(word);
        classlist_save(&element, &words);
    }
    Ok(Value::Undefined)
}

fn classlist_remove(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(element) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let word = vm.to_string(&arg(args, 0))?;
    let mut words = classlist_words(&element);
    words.retain(|item| item != &word);
    classlist_save(&element, &words);
    Ok(Value::Undefined)
}

fn classlist_contains(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(element) = this_obj(this) else {
        return Ok(Value::Bool(false));
    };
    let word = vm.to_string(&arg(args, 0))?;
    Ok(Value::Bool(classlist_words(&element).contains(&word)))
}

fn classlist_toggle(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(element) = this_obj(this) else {
        return Ok(Value::Bool(false));
    };
    let word = vm.to_string(&arg(args, 0))?;
    let mut words = classlist_words(&element);
    if let Some(position) = words.iter().position(|item| item == &word) {
        words.remove(position);
        classlist_save(&element, &words);
        Ok(Value::Bool(false))
    } else {
        words.push(word);
        classlist_save(&element, &words);
        Ok(Value::Bool(true))
    }
}

// ----------------------------------------------------------------- document

fn doc_get_title(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(document) = this_obj(this) else {
        return Ok(Value::from_string(String::new()));
    };
    Ok(Value::from_string(match find_by_tag(&document, "title").into_iter().next() {
        Some(title) => text_content(&title).trim().to_string(),
        None => String::new(),
    }))
}

fn doc_set_title(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let text = vm.to_string(&arg(args, 0))?;
    let title = match find_by_tag(&document, "title").into_iter().next() {
        Some(title) => title,
        None => {
            let proto = hidden_object(&document, "__element_proto__")
                .unwrap_or_else(|| vm.new_object());
            let title = make_element(vm, &document, &proto, "title", &[]);
            if let Some(head) = hidden_object(&document, "__head__") {
                append_child(&head, &title);
            } else {
                append_child(&document, &title);
            }
            title
        }
    };
    set_text_content(vm, &title, &text);
    Ok(Value::Undefined)
}

fn doc_get_body(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(document) = this_obj(this) else {
        return Ok(Value::Null);
    };
    Ok(match hidden_object(&document, "__body__") {
        Some(body) => Value::Object(body),
        None => Value::Null,
    })
}

fn doc_get_head(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(document) = this_obj(this) else {
        return Ok(Value::Null);
    };
    Ok(match hidden_object(&document, "__head__") {
        Some(head) => Value::Object(head),
        None => Value::Null,
    })
}

fn doc_get_html(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(document) = this_obj(this) else {
        return Ok(Value::Null);
    };
    Ok(match hidden_object(&document, "__html__") {
        Some(html) => Value::Object(html),
        None => Value::Null,
    })
}

fn doc_get_url(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(document) = this_obj(this) else {
        return Ok(Value::from_string(String::new()));
    };
    Ok(match hidden(&document, "__url__") {
        Some(Value::Str(url)) => Value::from_string(url.to_string()),
        _ => Value::from_string(String::new()),
    })
}

fn doc_get_ready_state(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = (vm, this);
    Ok(Value::str("complete"))
}

fn doc_get_cookie(vm: &mut Vm, this: &Value, _: &[Value], _: bool) -> Result<Value, JsError> {
    let _ = vm;
    let Some(document) = this_obj(this) else {
        return Ok(Value::from_string(String::new()));
    };
    let url = match hidden(&document, "__url__") {
        Some(Value::Str(url)) => url.to_string(),
        _ => String::new(),
    };
    Ok(Value::from_string(crate::cookie_for(&url)))
}

fn doc_set_cookie(vm: &mut Vm, this: &Value, args: &[Value], _: bool) -> Result<Value, JsError> {
    let Some(document) = this_obj(this) else {
        return Ok(Value::Undefined);
    };
    let text = vm.to_string(&arg(args, 0))?;
    let url = match hidden(&document, "__url__") {
        Some(Value::Str(url)) => url.to_string(),
        _ => String::new(),
    };
    crate::store_cookie(&url, &text);
    Ok(Value::Undefined)
}

fn get_document_node_type(
    _vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _: bool,
) -> Result<Value, JsError> {
    Ok(Value::Number(9.0))
}
