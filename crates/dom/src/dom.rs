//! A small live DOM tree for page scripts.
//!
//! Nodes are plain JavaScript objects tagged with hidden (non-enumerable)
//! slots so page code can read/write the usual properties while `Object.keys`,
//! `JSON.stringify` and friends never see the internals:
//!
//! * element: `__dom__` = "element", `__tag__`, `__attrs__` (object),
//!   `__children__` (array), `__parent__`, `__owner__` (document)
//! * text: `__dom__` = "text", `__text__`, `__parent__`
//!
//! This module holds the tree operations, the tolerant HTML parser, the
//! serializer used to feed `vantheor_browser::Document`, a CSS-subset selector
//! matcher and event dispatch. `dom_api.rs` exposes them to JavaScript.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use vantheor_js::value::{Object, ObjRef, Value};

pub const HIDDEN_KIND: &str = "__dom__";
pub const HIDDEN_TAG: &str = "__tag__";
pub const HIDDEN_ATTRS: &str = "__attrs__";
pub const HIDDEN_CHILDREN: &str = "__children__";
pub const HIDDEN_PARENT: &str = "__parent__";
pub const HIDDEN_OWNER: &str = "__owner__";
pub const HIDDEN_TEXT: &str = "__text__";
pub const HIDDEN_VALUE: &str = "__value__";
pub const HIDDEN_CHECKED: &str = "__checked__";
pub const HIDDEN_LISTENERS: &str = "__listeners__";
pub const HIDDEN_CURRENT_SCRIPT: &str = "__current_script__";
pub const HIDDEN_PENDING_SUBMIT: &str = "__pending_submit__";
pub const HIDDEN_PENDING_NAV: &str = "__pending_nav__";
pub const HIDDEN_STYLE: &str = "__style__";
pub const HIDDEN_ACTIVE: &str = "__active__";

pub fn hidden(node: &ObjRef, key: &str) -> Option<Value> {
    node.borrow().get_own(key).map(|prop| prop.value.clone())
}

pub fn set_hidden(node: &ObjRef, key: &str, value: Value) {
    node.borrow_mut().define_method(key, value);
}

pub fn hidden_object(node: &ObjRef, key: &str) -> Option<ObjRef> {
    match hidden(node, key) {
        Some(Value::Object(obj)) => Some(obj),
        _ => None,
    }
}

pub fn kind_of(node: &ObjRef) -> String {
    match hidden(node, HIDDEN_KIND) {
        Some(Value::Str(text)) => text.to_string(),
        _ => String::new(),
    }
}

pub fn tag_of(node: &ObjRef) -> Option<String> {
    match hidden(node, HIDDEN_TAG) {
        Some(Value::Str(text)) => Some(text.to_string()),
        _ => None,
    }
}

pub fn text_of(node: &ObjRef) -> Option<String> {
    match hidden(node, HIDDEN_TEXT) {
        Some(Value::Str(text)) => Some(text.to_string()),
        _ => None,
    }
}

pub fn is_element(node: &ObjRef) -> bool {
    kind_of(node) == "element"
}

pub fn is_text(node: &ObjRef) -> bool {
    kind_of(node) == "text"
}

pub fn owner_document(node: &ObjRef) -> Option<ObjRef> {
    hidden_object(node, HIDDEN_OWNER)
}

pub fn children_of(node: &ObjRef) -> Vec<ObjRef> {
    let mut out = Vec::new();
    if let Some(array) = hidden_object(node, HIDDEN_CHILDREN) {
        let borrowed = array.borrow();
        if let vantheor_js::value::ObjKind::Array(values) = &borrowed.kind {
            for value in values {
                if let Value::Object(obj) = value {
                    out.push(obj.clone());
                }
            }
        }
    }
    out
}

pub fn parent_of(node: &ObjRef) -> Option<ObjRef> {
    hidden_object(node, HIDDEN_PARENT)
}

pub fn attrs_of(node: &ObjRef) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(attrs) = hidden_object(node, HIDDEN_ATTRS) {
        let borrowed = attrs.borrow();
        for prop in &borrowed.props {
            if let Value::Str(text) = &prop.value {
                out.push((prop.key.clone(), text.to_string()));
            }
        }
    }
    out
}

pub fn get_attr(node: &ObjRef, name: &str) -> Option<String> {
    let attrs = hidden_object(node, HIDDEN_ATTRS)?;
    let borrowed = attrs.borrow();
    borrowed
        .get_own(name)
        .and_then(|prop| match &prop.value {
            Value::Str(text) => Some(text.to_string()),
            _ => None,
        })
}

pub fn set_attr(node: &ObjRef, name: &str, value: &str) {
    if let Some(attrs) = hidden_object(node, HIDDEN_ATTRS) {
        attrs
            .borrow_mut()
            .define_data(name, Value::from_string(value.to_string()));
    }
    if name == "value" {
        set_hidden(node, HIDDEN_VALUE, Value::from_string(value.to_string()));
    }
}

pub fn remove_attr(node: &ObjRef, name: &str) {
    if let Some(attrs) = hidden_object(node, HIDDEN_ATTRS) {
        attrs.borrow_mut().remove(name);
    }
}

/// Creates a detached element node.
pub fn make_element(
    vm: &vantheor_js::Vm,
    document: &ObjRef,
    proto: &ObjRef,
    tag: &str,
    attrs: &[(String, String)],
) -> ObjRef {
    let element = Rc::new(RefCell::new(Object::new(Some(proto.clone()))));
    set_hidden(&element, HIDDEN_KIND, Value::str("element"));
    set_hidden(&element, HIDDEN_TAG, Value::from_string(tag.to_string()));
    let attr_obj = vm.new_object();
    for (key, value) in attrs {
        attr_obj
            .borrow_mut()
            .define_data(key, Value::from_string(value.clone()));
    }
    set_hidden(&element, HIDDEN_ATTRS, Value::Object(attr_obj));
    set_hidden(&element, HIDDEN_CHILDREN, vm.new_array(Vec::new()));
    set_hidden(&element, HIDDEN_PARENT, Value::Null);
    set_hidden(&element, HIDDEN_OWNER, Value::Object(document.clone()));
    for (key, value) in attrs {
        if key == "value" {
            set_hidden(&element, HIDDEN_VALUE, Value::from_string(value.clone()));
        }
        if key == "checked" {
            set_hidden(&element, HIDDEN_CHECKED, Value::Bool(true));
        }
    }
    element
}

pub fn make_text(vm: &vantheor_js::Vm, document: &ObjRef, text: &str) -> ObjRef {
    let node = Rc::new(RefCell::new(Object::new(Some(
        vm.builtins.object_proto.clone(),
    ))));
    set_hidden(&node, HIDDEN_KIND, Value::str("text"));
    set_hidden(&node, HIDDEN_TEXT, Value::from_string(text.to_string()));
    set_hidden(&node, HIDDEN_PARENT, Value::Null);
    set_hidden(&node, HIDDEN_OWNER, Value::Object(document.clone()));
    node
}

fn array_push(array: &ObjRef, value: Value) {
    if let vantheor_js::value::ObjKind::Array(values) = &mut array.borrow_mut().kind {
        values.push(value);
    }
}

fn array_remove(array: &ObjRef, target: &ObjRef) {
    if let vantheor_js::value::ObjKind::Array(values) = &mut array.borrow_mut().kind {
        values.retain(|value| match value {
            Value::Object(obj) => !Rc::ptr_eq(obj, target),
            _ => true,
        });
    }
}

/// Appends `child` to `parent`, detaching it from any previous parent.
pub fn append_child(parent: &ObjRef, child: &ObjRef) {
    detach(child);
    if let Some(array) = hidden_object(parent, HIDDEN_CHILDREN) {
        array_push(&array, Value::Object(child.clone()));
    }
    set_hidden(child, HIDDEN_PARENT, Value::Object(parent.clone()));
}

/// Inserts `child` before `reference` (or appends when the reference is not a
/// child of `parent`).
pub fn insert_before(parent: &ObjRef, child: &ObjRef, reference: Option<&ObjRef>) {
    let Some(reference) = reference else {
        append_child(parent, child);
        return;
    };
    detach(child);
    let mut inserted = false;
    if let Some(array) = hidden_object(parent, HIDDEN_CHILDREN) {
        if let vantheor_js::value::ObjKind::Array(values) = &mut array.borrow_mut().kind {
            if let Some(index) = values.iter().position(|value| match value {
                Value::Object(obj) => Rc::ptr_eq(obj, reference),
                _ => false,
            }) {
                values.insert(index, Value::Object(child.clone()));
                inserted = true;
            } else {
                values.push(Value::Object(child.clone()));
                inserted = true;
            }
        }
    }
    let _ = inserted;
    set_hidden(child, HIDDEN_PARENT, Value::Object(parent.clone()));
}

pub fn detach(child: &ObjRef) {
    if let Some(parent) = parent_of(child) {
        if let Some(array) = hidden_object(&parent, HIDDEN_CHILDREN) {
            array_remove(&array, child);
        }
    }
    set_hidden(child, HIDDEN_PARENT, Value::Null);
}

pub fn remove_child(parent: &ObjRef, child: &ObjRef) -> bool {
    if let Some(parent_of_child) = parent_of(child) {
        if Rc::ptr_eq(&parent_of_child, parent) {
            detach(child);
            return true;
        }
    }
    false
}

// ------------------------------------------------------------------- parsing

pub fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut at = 0usize;
    while at < bytes.len() {
        if bytes[at] != b'&' {
            let start = at;
            while at < bytes.len() && bytes[at] != b'&' {
                at += 1;
            }
            out.push_str(&text[start..at]);
            continue;
        }
        let rest = &text[at..];
        let Some(end) = rest.find(';').filter(|end| *end <= 10) else {
            out.push('&');
            at += 1;
            continue;
        };
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "copy" => Some('©'),
            "middot" => Some('·'),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "laquo" => Some('«'),
            "raquo" => Some('»'),
            "times" => Some('×'),
            _ => {
                if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(decimal) = entity.strip_prefix('#') {
                    decimal.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(character) => {
                out.push(character);
                at += end + 1;
            }
            None => {
                out.push('&');
                at += 1;
            }
        }
    }
    out
}

pub fn escape_text(text: &str, out: &mut String) {
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(character),
        }
    }
}

pub fn escape_attr(text: &str, out: &mut String) {
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(character),
        }
    }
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

/// Parses attributes starting right after the tag name. Returns the attribute
/// list, the offset after the closing `>` and whether the tag self-closed.
fn parse_attrs(html: &str, start: usize) -> (Vec<(String, String)>, usize, bool) {
    let bytes = html.as_bytes();
    let mut cursor = start;
    let mut attrs = Vec::new();
    let mut self_closing = false;
    while cursor < bytes.len() {
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= bytes.len() {
            break;
        }
        if bytes[cursor] == b'>' {
            return (attrs, cursor + 1, self_closing);
        }
        if bytes[cursor] == b'/' {
            self_closing = true;
            cursor += 1;
            continue;
        }
        let name_start = cursor;
        while cursor < bytes.len()
            && !bytes[cursor].is_ascii_whitespace()
            && bytes[cursor] != b'='
            && bytes[cursor] != b'>'
            && bytes[cursor] != b'/'
        {
            cursor += 1;
        }
        if cursor == name_start {
            cursor += 1;
            continue;
        }
        let name = html[name_start..cursor].to_ascii_lowercase();
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let mut value = String::new();
        if cursor < bytes.len() && bytes[cursor] == b'=' {
            cursor += 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < bytes.len() && (bytes[cursor] == b'"' || bytes[cursor] == b'\'') {
                let quote = bytes[cursor];
                cursor += 1;
                let value_start = cursor;
                while cursor < bytes.len() && bytes[cursor] != quote {
                    cursor += 1;
                }
                value = decode_entities(&html[value_start..cursor]);
                if cursor < bytes.len() {
                    cursor += 1;
                }
            } else {
                let value_start = cursor;
                while cursor < bytes.len()
                    && !bytes[cursor].is_ascii_whitespace()
                    && bytes[cursor] != b'>'
                {
                    cursor += 1;
                }
                value = decode_entities(&html[value_start..cursor]);
            }
        }
        attrs.push((name, value));
    }
    (attrs, bytes.len(), self_closing)
}

/// Parses `html` and appends the resulting nodes to `parent`.
pub fn parse_into(vm: &mut vantheor_js::Vm, document: &ObjRef, proto: &ObjRef, parent: &ObjRef, html: &str) {
    let bytes = html.as_bytes();
    let mut stack: Vec<ObjRef> = vec![parent.clone()];
    let mut pos = 0usize;
    let mut text = String::new();
    let flush = |vm: &mut vantheor_js::Vm, stack: &[ObjRef], text: &mut String| {
        if text.is_empty() {
            return;
        }
        let node = make_text(vm, document, text);
        append_child(stack.last().unwrap(), &node);
        text.clear();
    };
    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            let next = html[pos..].find('<').map(|offset| pos + offset).unwrap_or(bytes.len());
            text.push_str(&decode_entities(&html[pos..next]));
            pos = next;
            continue;
        }
        if html[pos..].starts_with("<!--") {
            flush(vm, &stack, &mut text);
            pos = html[pos + 4..]
                .find("-->")
                .map(|offset| pos + 4 + offset + 3)
                .unwrap_or(bytes.len());
            continue;
        }
        if html[pos..].starts_with("<!") || html[pos..].starts_with("<?") {
            flush(vm, &stack, &mut text);
            pos = html[pos..].find('>').map(|offset| pos + offset + 1).unwrap_or(bytes.len());
            continue;
        }
        if bytes.get(pos + 1) == Some(&b'/') {
            flush(vm, &stack, &mut text);
            let Some(close) = html[pos + 2..].find('>') else {
                break;
            };
            let name = html[pos + 2..pos + 2 + close]
                .trim()
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if let Some(index) = stack
                .iter()
                .rposition(|element| tag_of(element).as_deref() == Some(name.as_str()))
            {
                if index >= 1 {
                    stack.truncate(index);
                }
            }
            pos = pos + 2 + close + 1;
            continue;
        }
        // Opening tag: the name must start with an ASCII letter.
        if !bytes
            .get(pos + 1)
            .map(|byte| byte.is_ascii_alphabetic())
            .unwrap_or(false)
        {
            text.push('<');
            pos += 1;
            continue;
        }
        let name_start = pos + 1;
        let mut cursor = name_start;
        while cursor < bytes.len()
            && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'-' || bytes[cursor] == b':')
        {
            cursor += 1;
        }
        let tag = html[name_start..cursor].to_ascii_lowercase();
        let (attrs, tag_end, self_closing) = parse_attrs(html, cursor);
        flush(vm, &stack, &mut text);
        // Implicitly close siblings the way browsers do for common lists and
        // paragraphs.
        loop {
            let Some(top) = stack.last().and_then(|element| tag_of(element)) else {
                break;
            };
            if stack.len() <= 1 {
                break;
            }
            let closes = match (top.as_str(), tag.as_str()) {
                ("p", "p" | "div" | "ul" | "ol" | "li" | "h1" | "h2" | "h3" | "h4" | "table" | "form" | "section" | "article" | "header" | "footer" | "nav" | "pre" | "blockquote") => true,
                ("li", "li") => true,
                ("option", "option") => true,
                ("td" | "th", "td" | "th" | "tr") => true,
                ("tr", "tr") => true,
                ("dt" | "dd", "dt" | "dd") => true,
                _ => false,
            };
            if closes {
                stack.pop();
            } else {
                break;
            }
        }
        let element = make_element(vm, document, proto, &tag, &attrs);
        append_child(stack.last().unwrap(), &element);
        if is_void_tag(&tag) || self_closing {
            pos = tag_end;
            continue;
        }
        if matches!(tag.as_str(), "script" | "style" | "title" | "textarea") {
            let close_pattern = format!("</{tag}");
            if let Some(offset) = find_ignore_case(&html[tag_end..], &close_pattern) {
                let content = &html[tag_end..tag_end + offset];
                if tag == "script" {
                    set_hidden(
                        &element,
                        "__script_text__",
                        Value::from_string(content.to_string()),
                    );
                } else if !content.is_empty() {
                    let node = make_text(vm, document, content);
                    append_child(&element, &node);
                }
                let after = tag_end + offset + close_pattern.len();
                pos = html[after..].find('>').map(|offset| after + offset + 1).unwrap_or(bytes.len());
            } else {
                pos = bytes.len();
            }
            continue;
        }
        stack.push(element);
        pos = tag_end;
    }
    flush(vm, &stack, &mut text);
}

// -------------------------------------------------------------- serialization

/// Serializes the document's children back to HTML for the layout engine.
pub fn serialize(document: &ObjRef) -> String {
    let mut out = String::new();
    for child in children_of(document) {
        serialize_node(&child, &mut out);
    }
    out
}

fn serialize_node(node: &ObjRef, out: &mut String) {
    if is_text(node) {
        if let Some(text) = text_of(node) {
            escape_text(&text, out);
        }
        return;
    }
    let Some(tag) = tag_of(node) else {
        return;
    };
    if tag == "script" || tag == "noscript" || tag == "template" {
        return;
    }
    out.push('<');
    out.push_str(&tag);
    let attrs = attrs_of(node);
    let mut has_action = false;
    for (key, value) in &attrs {
        if key == "action" {
            has_action = true;
        }
        if key == "value" && tag != "input" {
            // keep value attributes on non-input tags
        }
        out.push(' ');
        out.push_str(key);
        out.push_str("=\"");
        escape_attr(value, out);
        out.push('"');
    }
    if tag == "input" {
        // The layout parser reads the submit target from the input itself, so
        // lift the enclosing form's action onto the input.
        if !has_action {
            if let Some(action) = enclosing_form_attr(node, "action") {
                out.push_str(" action=\"");
                escape_attr(&action, out);
                out.push('"');
            }
        }
        if let Some(Value::Str(value)) = hidden(node, HIDDEN_VALUE) {
            if !attrs.iter().any(|(key, _)| key == "value") && !value.is_empty() {
                out.push_str(" value=\"");
                escape_attr(&value, out);
                out.push('"');
            }
        }
    }
    if tag == "textarea" {
        out.push('>');
        if let Some(Value::Str(value)) = hidden(node, HIDDEN_VALUE) {
            escape_text(&value, out);
        }
        out.push_str("</textarea>");
        return;
    }
    out.push('>');
    if is_void_tag(&tag) {
        return;
    }
    for child in children_of(node) {
        serialize_node(&child, out);
    }
    out.push_str("</");
    out.push_str(&tag);
    out.push('>');
}

fn enclosing_form_attr(node: &ObjRef, name: &str) -> Option<String> {
    let mut cursor = parent_of(node);
    while let Some(current) = cursor {
        if tag_of(&current).as_deref() == Some("form") {
            if let Some(value) = get_attr(&current, name) {
                return Some(value);
            }
            return None;
        }
        cursor = parent_of(&current);
    }
    None
}

pub fn enclosing_form(node: &ObjRef) -> Option<ObjRef> {
    let mut cursor = parent_of(node);
    while let Some(current) = cursor {
        if tag_of(&current).as_deref() == Some("form") {
            return Some(current);
        }
        cursor = parent_of(&current);
    }
    None
}

// --------------------------------------------------------------- text content

pub fn text_content(node: &ObjRef) -> String {
    if is_text(node) {
        return text_of(node).unwrap_or_default();
    }
    let mut out = String::new();
    if let Some(tag) = tag_of(node) {
        if tag == "script" || tag == "style" {
            return out;
        }
    }
    for child in children_of(node) {
        out.push_str(&text_content(&child));
    }
    out
}

pub fn set_text_content(vm: &vantheor_js::Vm, node: &ObjRef, text: &str) {
    let Some(document) = owner_document(node) else {
        return;
    };
    for child in children_of(node) {
        detach(&child);
    }
    if let Some(array) = hidden_object(node, HIDDEN_CHILDREN) {
        if let vantheor_js::value::ObjKind::Array(values) = &mut array.borrow_mut().kind {
            values.clear();
        }
    }
    if !text.is_empty() {
        let text_node = make_text(vm, &document, text);
        append_child(node, &text_node);
    }
}

// ------------------------------------------------------------------- queries

fn descendants(node: &ObjRef, out: &mut Vec<ObjRef>) {
    for child in children_of(node) {
        if is_element(&child) {
            out.push(child.clone());
            descendants(&child, out);
        }
    }
}

pub fn find_by_id(root: &ObjRef, id: &str) -> Option<ObjRef> {
    let mut all = Vec::new();
    if is_element(root) {
        if get_attr(root, "id").as_deref() == Some(id) {
            return Some(root.clone());
        }
    }
    descendants(root, &mut all);
    all.into_iter()
        .find(|node| get_attr(node, "id").as_deref() == Some(id))
}

pub fn find_by_tag(root: &ObjRef, tag: &str) -> Vec<ObjRef> {
    let mut all = Vec::new();
    if is_element(root) && (tag == "*" || tag_of(root).as_deref() == Some(tag)) {
        all.push(root.clone());
    }
    let mut below = Vec::new();
    descendants(root, &mut below);
    for node in below {
        if tag == "*" || tag_of(&node).as_deref() == Some(tag) {
            all.push(node);
        }
    }
    all
}

pub fn find_by_class(root: &ObjRef, class_name: &str) -> Vec<ObjRef> {
    let wanted: Vec<&str> = class_name.split_whitespace().collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut all = Vec::new();
    if is_element(root) {
        all.push(root.clone());
    }
    let mut below = Vec::new();
    descendants(root, &mut below);
    all.extend(below);
    all.into_iter()
        .filter(|node| {
            let classes = get_attr(node, "class").unwrap_or_default();
            let present: Vec<&str> = classes.split_whitespace().collect();
            wanted.iter().all(|want| present.contains(want))
        })
        .collect()
}

#[derive(Default, Clone)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>)>,
}

struct Part {
    compound: Compound,
    child: bool,
}

fn parse_compound(text: &str) -> Option<Compound> {
    let mut compound = Compound::default();
    let bytes = text.as_bytes();
    let mut at = 0usize;
    while at < bytes.len() {
        match bytes[at] {
            b'*' => at += 1,
            b'#' => {
                at += 1;
                let start = at;
                while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || matches!(bytes[at], b'-' | b'_')) {
                    at += 1;
                }
                if at == start {
                    return None;
                }
                compound.id = Some(text[start..at].to_string());
            }
            b'.' => {
                at += 1;
                let start = at;
                while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || matches!(bytes[at], b'-' | b'_')) {
                    at += 1;
                }
                if at == start {
                    return None;
                }
                compound.classes.push(text[start..at].to_string());
            }
            b'[' => {
                at += 1;
                let start = at;
                while at < bytes.len() && bytes[at] != b']' {
                    at += 1;
                }
                if at >= bytes.len() {
                    return None;
                }
                let inside = &text[start..at];
                at += 1;
                if let Some((name, value)) = inside.split_once('=') {
                    let value = value.trim().trim_matches('"').trim_matches('\'');
                    compound
                        .attrs
                        .push((name.trim().to_ascii_lowercase(), Some(value.to_string())));
                } else {
                    compound.attrs.push((inside.trim().to_ascii_lowercase(), None));
                }
            }
            _ => {
                let start = at;
                while at < bytes.len()
                    && (bytes[at].is_ascii_alphanumeric() || matches!(bytes[at], b'-' | b'_'))
                {
                    at += 1;
                }
                if at == start {
                    return None;
                }
                compound.tag = Some(text[start..at].to_ascii_lowercase());
            }
        }
    }
    Some(compound)
}

fn parse_selector_list(text: &str) -> Vec<Vec<Part>> {
    let mut groups = Vec::new();
    for group in text.split(',') {
        let mut parts: Vec<Part> = Vec::new();
        let mut child = false;
        for token in group.split_whitespace() {
            if token == ">" {
                child = true;
                continue;
            }
            if let Some(compound) = parse_compound(token) {
                parts.push(Part {
                    compound,
                    child,
                });
            }
            child = false;
        }
        if !parts.is_empty() {
            groups.push(parts);
        }
    }
    groups
}

fn matches_compound(node: &ObjRef, compound: &Compound) -> bool {
    if !is_element(node) {
        return false;
    }
    if let Some(tag) = &compound.tag {
        if tag_of(node).as_deref() != Some(tag.as_str()) {
            return false;
        }
    }
    if let Some(id) = &compound.id {
        if get_attr(node, "id").as_deref() != Some(id.as_str()) {
            return false;
        }
    }
    if !compound.classes.is_empty() {
        let classes = get_attr(node, "class").unwrap_or_default();
        let present: Vec<&str> = classes.split_whitespace().collect();
        if !compound.classes.iter().all(|want| present.contains(&want.as_str())) {
            return false;
        }
    }
    for (name, value) in &compound.attrs {
        match get_attr(node, name) {
            None => return false,
            Some(actual) => {
                if let Some(wanted) = value {
                    if &actual != wanted {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn matches_parts(node: &ObjRef, parts: &[Part]) -> bool {
    let Some((last, rest)) = parts.split_last() else {
        return false;
    };
    if !matches_compound(node, &last.compound) {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    let mut cursor = parent_of(node);
    if last.child {
        return cursor
            .map(|parent| matches_parts(&parent, rest))
            .unwrap_or(false);
    }
    while let Some(current) = cursor {
        if matches_parts(&current, rest) {
            return true;
        }
        cursor = parent_of(&current);
    }
    false
}

/// Returns every descendant of `root` matching the selector list.
pub fn query_all(root: &ObjRef, selector: &str) -> Vec<ObjRef> {
    let groups = parse_selector_list(selector);
    if groups.is_empty() {
        return Vec::new();
    }
    let mut all = Vec::new();
    descendants(root, &mut all);
    all.into_iter()
        .filter(|node| groups.iter().any(|parts| matches_parts(node, parts)))
        .collect()
}

pub fn query_one(root: &ObjRef, selector: &str) -> Option<ObjRef> {
    query_all(root, selector).into_iter().next()
}

// -------------------------------------------------------------------- events

pub fn listener_array(vm: &vantheor_js::Vm, node: &ObjRef, event: &str, create: bool) -> Option<ObjRef> {
    let listeners = if let Some(listeners) = hidden_object(node, HIDDEN_LISTENERS) {
        listeners
    } else if create {
        let listeners = vm.new_object();
        set_hidden(node, HIDDEN_LISTENERS, Value::Object(listeners.clone()));
        listeners
    } else {
        return None;
    };
    let existing = listeners
        .borrow()
        .get_own(event)
        .and_then(|prop| prop.value.as_object());
    if let Some(existing) = existing {
        return Some(existing);
    }
    if !create {
        return None;
    }
    let array = vm
        .new_array(Vec::new())
        .as_object()
        .expect("new_array returns an object");
    listeners
        .borrow_mut()
        .define_method(event, Value::Object(array.clone()));
    Some(array)
}

pub fn make_event(_vm: &vantheor_js::Vm, event_proto: &ObjRef, kind: &str, target: &ObjRef) -> ObjRef {
    let event = Rc::new(RefCell::new(Object::new(Some(event_proto.clone()))));
    {
        let mut borrowed = event.borrow_mut();
        borrowed.define_data("type", Value::from_string(kind.to_string()));
        borrowed.define_data("target", Value::Object(target.clone()));
        borrowed.define_data("currentTarget", Value::Object(target.clone()));
        borrowed.define_data("defaultPrevented", Value::Bool(false));
        borrowed.define_method("__stopped__", Value::Bool(false));
    }
    event
}

/// Dispatches an event at `target`, bubbling through ancestors up to the
/// document. Returns true when a handler called `preventDefault`.
pub fn dispatch_event(vm: &mut vantheor_js::Vm, target: &ObjRef, kind: &str, bubbles: bool) -> Result<bool, vantheor_js::JsError> {
    let document = owner_document(target);
    let event_proto = document
        .as_ref()
        .and_then(|doc| hidden_object(doc, "__event_proto__"));
    let event = match &event_proto {
        Some(proto) => make_event(vm, proto, kind, target),
        None => {
            let proto = vm.new_object();
            make_event(vm, &proto, kind, target)
        }
    };
    let event_value = Value::Object(event.clone());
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
        // Inline `on<event>` attribute first, then registered listeners.
        let attr_name = format!("on{kind}");
        if let Some(source) = get_attr(&node, &attr_name) {
            let wrapped = format!("(function(event) {{ {source} }})");
            if let Ok(function) = vm.eval_named(&wrapped, &attr_name) {
                let _ = vm.call_value(&function, Value::Object(node.clone()), &[event_value.clone()]);
            }
        }
        let listeners = listener_array(vm, &node, kind, false);
        if let Some(array) = listeners {
            let handlers: Vec<Value> = {
                let borrowed = array.borrow();
                match &borrowed.kind {
                    vantheor_js::value::ObjKind::Array(values) => values.clone(),
                    _ => Vec::new(),
                }
            };
            for handler in handlers {
                if handler.is_callable() {
                    let _ = vm.call_value(&handler, Value::Object(node.clone()), &[event_value.clone()]);
                }
            }
        }
        let stopped = matches!(hidden(&event, "__stopped__"), Some(Value::Bool(true)));
        if stopped || !bubbles {
            break;
        }
        current = parent_of(&node).or_else(|| document.clone().filter(|doc| !Rc::ptr_eq(doc, &node)));
    }
    Ok(matches!(
        hidden(&event, "defaultPrevented"),
        Some(Value::Bool(true))
    ))
}

/// Resolves `href` against the address it was found on.
///
/// Absolute URLs and `//host/path` are taken as written, `/path` keeps the
/// current authority, anything else is joined to the current directory.
/// Fragments and non-HTTP schemes (mailto:, javascript:) resolve to the page
/// itself, because the engine does not implement them.
pub fn resolve(base: &str, href: &str) -> String {
    let href = href.trim();
    let href = href.split('#').next().unwrap_or("");
    if href.is_empty() {
        return base.to_string();
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return href.to_string();
    }
    if lower.starts_with("mailto:") || lower.starts_with("javascript:") || lower.starts_with("about:") {
        return base.to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        return href.to_string();
    };
    let authority = match rest.find('/') {
        Some(at) => &rest[..at],
        None => rest,
    };
    if let Some(stripped) = href.strip_prefix("//") {
        return format!("{scheme}://{stripped}");
    }
    if href.starts_with('/') {
        return format!("{scheme}://{authority}{href}");
    }
    let directory = match rest.rfind('/') {
        Some(at) if at > authority.len() => &rest[authority.len() + 1..=at],
        _ => "",
    };
    format!("{scheme}://{authority}/{directory}{href}")
}
