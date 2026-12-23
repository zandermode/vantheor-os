//! Standard library: prototypes, constructors and native functions.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU64, Ordering};

#[allow(unused_imports)]
use crate::math::F64Ext;
use crate::numfmt;
use crate::value::*;
use crate::vm::{Builtins, Vm};

pub fn create() -> Builtins {
    let object_proto = Rc::new(RefCell::new(Object::new(None)));
    let function_proto = Rc::new(RefCell::new(Object {
        proto: Some(object_proto.clone()),
        props: Vec::new(),
        kind: ObjKind::Function(Function::native("", 0, empty_native)),
        extensible: true,
    }));
    let array_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let string_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let number_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let boolean_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let error_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let type_error_proto = Rc::new(RefCell::new(Object::new(Some(error_proto.clone()))));
    let range_error_proto = Rc::new(RefCell::new(Object::new(Some(error_proto.clone()))));
    let reference_error_proto = Rc::new(RefCell::new(Object::new(Some(error_proto.clone()))));
    let syntax_error_proto = Rc::new(RefCell::new(Object::new(Some(error_proto.clone()))));
    let map_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let set_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let date_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let regexp_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let iterator_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let promise_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let generator_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    let symbol_proto = Rc::new(RefCell::new(Object::new(Some(object_proto.clone()))));
    {
        error_proto.borrow_mut().define_method("name", Value::str("Error"));
        error_proto.borrow_mut().define_method("message", Value::str(""));
        type_error_proto.borrow_mut().define_method("name", Value::str("TypeError"));
        range_error_proto.borrow_mut().define_method("name", Value::str("RangeError"));
        reference_error_proto.borrow_mut().define_method("name", Value::str("ReferenceError"));
        syntax_error_proto.borrow_mut().define_method("name", Value::str("SyntaxError"));
    }
    Builtins {
        object_proto,
        function_proto,
        array_proto,
        string_proto,
        number_proto,
        boolean_proto,
        error_proto,
        type_error_proto,
        range_error_proto,
        reference_error_proto,
        syntax_error_proto,
        map_proto,
        set_proto,
        date_proto,
        regexp_proto,
        iterator_proto,
        promise_proto,
        generator_proto,
        symbol_proto,
    }
}

fn empty_native(
    _vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Undefined)
}

pub fn native_object(vm: &Vm, name: &str, arity: u32, f: NativeFn) -> ObjRef {
    Rc::new(RefCell::new(Object {
        proto: Some(vm.builtins.function_proto.clone()),
        props: Vec::new(),
        kind: ObjKind::Function(Function::native(name, arity, f)),
        extensible: true,
    }))
}

fn method(vm: &Vm, proto: &ObjRef, name: &str, arity: u32, f: NativeFn) {
    let function = Value::Object(native_object(vm, name, arity, f));
    proto.borrow_mut().define_method(name, function);
}

fn constructor(
    vm: &Vm,
    proto: &ObjRef,
    name: &str,
    arity: u32,
    f: NativeFn,
) -> ObjRef {
    let ctor = native_object(vm, name, arity, f);
    {
        let mut borrowed = ctor.borrow_mut();
        borrowed.define(Prop {
            key: "prototype".to_string(),
            value: Value::Object(proto.clone()),
            get: None,
            set: None,
            writable: false,
            enumerable: false,
            configurable: false,
        });
    }
    {
        let mut borrowed = proto.borrow_mut();
        borrowed.define(Prop {
            key: "constructor".to_string(),
            value: Value::Object(ctor.clone()),
            get: None,
            set: None,
            writable: true,
            enumerable: false,
            configurable: true,
        });
    }
    ctor
}

pub fn define_global(vm: &mut Vm, name: &str, value: Value) {
    Env::declare(&vm.globals, name, value.clone());
    vm.global_obj.borrow_mut().define(Prop {
        key: name.to_string(),
        value,
        get: None,
        set: None,
        writable: true,
        enumerable: false,
        configurable: true,
    });
}

pub fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

pub fn this_string(vm: &mut Vm, this: &Value) -> Result<String, JsError> {
    if let Value::Object(obj) = this {
        let inner = {
            let borrowed = obj.borrow();
            match &borrowed.kind {
                ObjKind::Boxed(value) => Some(value.clone()),
                _ => None,
            }
        };
        if let Some(inner) = inner {
            return vm.to_string(&inner);
        }
    }
    vm.to_string(this)
}

pub fn this_number(vm: &mut Vm, this: &Value) -> Result<f64, JsError> {
    if let Value::Object(obj) = this {
        let inner = {
            let borrowed = obj.borrow();
            match &borrowed.kind {
                ObjKind::Boxed(value) => Some(value.clone()),
                _ => None,
            }
        };
        if let Some(inner) = inner {
            return vm.to_number(&inner);
        }
    }
    vm.to_number(this)
}

pub fn length_of(vm: &mut Vm, value: &Value) -> Result<usize, JsError> {
    let length = vm.get_property(value, "length")?;
    let number = vm.to_number(&length)?;
    if number.is_nan() || number <= 0.0 {
        Ok(0)
    } else {
        Ok(number.trunc() as usize)
    }
}

pub fn arg_list(vm: &mut Vm, args: &[Value], index: usize) -> Result<Vec<Value>, JsError> {
    match args.get(index) {
        Some(value) if !value.is_nullish() => vm.iterable_values(value),
        _ => Ok(Vec::new()),
    }
}

fn make_boxed(vm: &Vm, proto: ObjRef, value: Value) -> Value {
    let _ = vm;
    Value::Object(Rc::new(RefCell::new(Object {
        proto: Some(proto),
        props: Vec::new(),
        kind: ObjKind::Boxed(value),
        extensible: true,
    })))
}

pub fn install(vm: &mut Vm) {
    install_object(vm);
    install_function(vm);
    install_boolean(vm);
    install_number(vm);
    install_math(vm);
    install_array(vm);
    install_string(vm);
    install_json(vm);
    install_errors(vm);
    install_map_set(vm);
    install_date(vm);
    install_regexp(vm);
    install_symbol(vm);
    install_iterator(vm);
    install_promise(vm);
    install_console(vm);
    install_globals(vm);
}

// ------------------------------------------------------------------ Object

fn object_ctor_native(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    match value {
        Value::Undefined | Value::Null | Value::Hole => Ok(Value::Object(vm.new_object())),
        Value::Object(_) => Ok(value),
        Value::Str(text) => Ok(make_boxed(
            vm,
            vm.builtins.string_proto.clone(),
            Value::Str(text),
        )),
        Value::Number(number) => Ok(make_boxed(
            vm,
            vm.builtins.number_proto.clone(),
            Value::Number(number),
        )),
        Value::Bool(flag) => Ok(make_boxed(
            vm,
            vm.builtins.boolean_proto.clone(),
            Value::Bool(flag),
        )),
    }
}

fn object_keys(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let keys = match arg(args, 0) {
        Value::Object(obj) => vm.own_keys(&obj, true),
        Value::Str(text) => (0..text.chars().count())
            .map(|index| numfmt::number_to_string(index as f64))
            .collect(),
        Value::Undefined | Value::Null => {
            return Err(vm.type_error("Object.keys 不能用于 undefined 或 null"));
        }
        _ => Vec::new(),
    };
    let values: Vec<Value> = keys.into_iter().map(Value::from_string).collect();
    Ok(vm.new_array(values))
}

fn object_values(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let keys = match &target {
        Value::Object(obj) => vm.own_keys(obj, true),
        Value::Str(text) => (0..text.chars().count())
            .map(|index| numfmt::number_to_string(index as f64))
            .collect(),
        _ => Vec::new(),
    };
    let mut values = Vec::with_capacity(keys.len());
    for key in keys {
        values.push(vm.get_property(&target, &key)?);
    }
    Ok(vm.new_array(values))
}

fn object_entries(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let keys = match &target {
        Value::Object(obj) => vm.own_keys(obj, true),
        Value::Str(text) => (0..text.chars().count())
            .map(|index| numfmt::number_to_string(index as f64))
            .collect(),
        _ => Vec::new(),
    };
    let mut entries = Vec::with_capacity(keys.len());
    for key in keys {
        let value = vm.get_property(&target, &key)?;
        entries.push(vm.new_array(vec![Value::from_string(key), value]));
    }
    Ok(vm.new_array(entries))
}

fn object_assign(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    for source in args.iter().skip(1) {
        if source.is_nullish() {
            continue;
        }
        let keys: Vec<String> = match source {
            Value::Object(obj) => vm.own_keys(obj, true),
            Value::Str(text) => (0..text.chars().count())
                .map(|index| numfmt::number_to_string(index as f64))
                .collect(),
            _ => Vec::new(),
        };
        for key in keys {
            let value = vm.get_property(source, &key)?;
            vm.set_property(&target, &key, value)?;
        }
    }
    Ok(target)
}

fn object_create(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let proto = match arg(args, 0) {
        Value::Null => None,
        Value::Object(obj) => Some(obj),
        _ => return Err(vm.type_error("Object.create 的原型必须是对象或 null")),
    };
    let obj = Rc::new(RefCell::new(Object::new(proto)));
    let props = arg(args, 1);
    if let Value::Object(descriptors) = &props {
        let keys = vm.own_keys(descriptors, true);
        for key in keys {
            let descriptor = vm.get_property(&props, &key)?;
            apply_descriptor(vm, &obj, &key, &descriptor)?;
        }
    }
    Ok(Value::Object(obj))
}

fn apply_descriptor(
    vm: &mut Vm,
    obj: &ObjRef,
    key: &str,
    descriptor: &Value,
) -> Result<(), JsError> {
    if !matches!(descriptor, Value::Object(_)) {
        return Err(vm.type_error("属性描述符必须是对象"));
    }
    let has_value = vm.has_property(
        &descriptor.as_object().unwrap(),
        "value",
    );
    let has_writable = vm.has_property(&descriptor.as_object().unwrap(), "writable");
    let has_get = vm.has_property(&descriptor.as_object().unwrap(), "get");
    let has_set = vm.has_property(&descriptor.as_object().unwrap(), "set");
    let enumerable = match vm.get_property(descriptor, "enumerable")? {
        Value::Undefined => false,
        other => other.truthy(),
    };
    let configurable = match vm.get_property(descriptor, "configurable")? {
        Value::Undefined => false,
        other => other.truthy(),
    };
    if has_get || has_set {
        let get = if has_get {
            let value = vm.get_property(descriptor, "get")?;
            if value.is_nullish() { None } else { Some(value) }
        } else {
            None
        };
        let set = if has_set {
            let value = vm.get_property(descriptor, "set")?;
            if value.is_nullish() { None } else { Some(value) }
        } else {
            None
        };
        obj.borrow_mut().define(Prop {
            key: key.to_string(),
            value: Value::Undefined,
            get,
            set,
            writable: false,
            enumerable,
            configurable,
        });
    } else {
        let value = if has_value {
            vm.get_property(descriptor, "value")?
        } else {
            Value::Undefined
        };
        let writable = if has_writable {
            vm.get_property(descriptor, "writable")?.truthy()
        } else {
            false
        };
        obj.borrow_mut().define(Prop {
            key: key.to_string(),
            value,
            get: None,
            set: None,
            writable,
            enumerable,
            configurable,
        });
    }
    Ok(())
}

fn object_define_property(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = match arg(args, 0) {
        Value::Object(obj) => obj,
        _ => return Err(vm.type_error("Object.defineProperty 的目标必须是对象")),
    };
    let key = vm.to_property_key(&arg(args, 1))?;
    apply_descriptor(vm, &target, &key, &arg(args, 2))?;
    Ok(Value::Object(target))
}

fn object_get_prototype(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    match arg(args, 0) {
        Value::Object(obj) => Ok(match obj.borrow().proto.clone() {
            Some(proto) => Value::Object(proto),
            None => Value::Null,
        }),
        Value::Null | Value::Undefined => {
            Err(vm.type_error("Object.getPrototypeOf 不能用于 null 或 undefined"))
        }
        Value::Str(_) => Ok(Value::Object(vm.builtins.string_proto.clone())),
        Value::Number(_) => Ok(Value::Object(vm.builtins.number_proto.clone())),
        Value::Bool(_) => Ok(Value::Object(vm.builtins.boolean_proto.clone())),
        Value::Hole => Ok(Value::Null),
    }
}

fn object_set_prototype(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let proto = match arg(args, 1) {
        Value::Null => None,
        Value::Object(obj) => Some(obj),
        _ => return Err(vm.type_error("原型必须是对象或 null")),
    };
    if let Value::Object(obj) = &target {
        obj.borrow_mut().proto = proto;
    }
    Ok(target)
}

fn object_get_own_names(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let keys = match arg(args, 0) {
        Value::Object(obj) => vm.own_keys(&obj, false),
        _ => Vec::new(),
    };
    Ok(vm.new_array(keys.into_iter().map(Value::from_string).collect()))
}

fn object_get_own_descriptor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = vm.to_property_key(&arg(args, 1))?;
    if let Value::Object(obj) = &target {
        let borrowed = obj.borrow();
        if let Some(prop) = borrowed.get_own(&key) {
            let descriptor = Rc::new(RefCell::new(Object::new(Some(
                vm.builtins.object_proto.clone(),
            ))));
            {
                let mut borrowed = descriptor.borrow_mut();
                if prop.is_accessor() {
                    borrowed.define_data(
                        "get",
                        prop.get.clone().unwrap_or(Value::Undefined),
                    );
                    borrowed.define_data(
                        "set",
                        prop.set.clone().unwrap_or(Value::Undefined),
                    );
                } else {
                    borrowed.define_data("value", prop.value.clone());
                    borrowed.define_data("writable", Value::Bool(prop.writable));
                }
                borrowed.define_data("enumerable", Value::Bool(prop.enumerable));
                borrowed.define_data("configurable", Value::Bool(prop.configurable));
            }
            return Ok(Value::Object(descriptor));
        }
    }
    Ok(Value::Undefined)
}

fn object_freeze(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    if let Value::Object(obj) = &target {
        let mut borrowed = obj.borrow_mut();
        borrowed.extensible = false;
        for prop in &mut borrowed.props {
            prop.configurable = false;
            prop.writable = false;
        }
    }
    let _ = vm;
    Ok(target)
}

fn object_is_frozen(
    _vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let frozen = match arg(args, 0) {
        Value::Object(obj) => {
            let borrowed = obj.borrow();
            !borrowed.extensible
                && borrowed
                    .props
                    .iter()
                    .all(|prop| !prop.configurable && !prop.writable)
        }
        _ => true,
    };
    Ok(Value::Bool(frozen))
}

fn object_is(
    _vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let a = arg(args, 0);
    let b = arg(args, 1);
    let same = match (&a, &b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_nan() && y.is_nan() {
                true
            } else if *x == 0.0 && *y == 0.0 {
                x.is_sign_positive() == y.is_sign_positive()
            } else {
                x == y
            }
        }
        _ => a.strict_eq(&b),
    };
    Ok(Value::Bool(same))
}

fn object_has_own(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let key = vm.to_property_key(&arg(args, 1))?;
    let result = match arg(args, 0) {
        Value::Object(obj) => {
            let borrowed = obj.borrow();
            if let Some(index) = array_index(&key) {
                matches!(borrowed.elements().and_then(|v| v.get(index)), Some(v) if !matches!(v, Value::Hole))
            } else {
                borrowed.get_own(&key).is_some()
            }
        }
        _ => false,
    };
    Ok(Value::Bool(result))
}

fn object_proto_to_string(
    _vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let tag = match this {
        Value::Undefined | Value::Hole => "Undefined",
        Value::Null => "Null",
        Value::Bool(_) => "Boolean",
        Value::Number(_) => "Number",
        Value::Str(_) => "String",
        Value::Object(obj) => {
            let borrowed = obj.borrow();
            match &borrowed.kind {
                ObjKind::Array(_) => "Array",
                ObjKind::Function(_) => "Function",
                ObjKind::Error => "Error",
                ObjKind::Map(_) => "Map",
                ObjKind::Set(_) => "Set",
                ObjKind::Date(_) => "Date",
                ObjKind::RegExp(_) => "RegExp",
                ObjKind::Arguments(_) => "Arguments",
                ObjKind::Boxed(Value::Str(_)) => "String",
                ObjKind::Boxed(Value::Number(_)) => "Number",
                ObjKind::Boxed(Value::Bool(_)) => "Boolean",
                _ => "Object",
            }
        }
    };
    Ok(Value::from_string(format!("[object {tag}]")))
}

fn object_proto_value_of(
    _vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(this.clone())
}

fn object_proto_has_own(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let key = vm.to_property_key(&arg(args, 0))?;
    let result = match this {
        Value::Object(obj) => {
            let borrowed = obj.borrow();
            if let Some(index) = array_index(&key) {
                matches!(borrowed.elements().and_then(|values| values.get(index)), Some(value) if !matches!(value, Value::Hole))
            } else {
                borrowed.get_own(&key).is_some()
            }
        }
        _ => false,
    };
    Ok(Value::Bool(result))
}

fn object_proto_is_prototype_of(
    _vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = match arg(args, 0) {
        Value::Object(obj) => obj,
        _ => return Ok(Value::Bool(false)),
    };
    let this_obj = match this {
        Value::Object(obj) => obj,
        _ => return Ok(Value::Bool(false)),
    };
    let mut cursor = target.borrow().proto.clone();
    while let Some(current) = cursor {
        if Rc::ptr_eq(&current, &this_obj) {
            return Ok(Value::Bool(true));
        }
        cursor = current.borrow().proto.clone();
    }
    Ok(Value::Bool(false))
}

fn object_proto_property_is_enumerable(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let key = vm.to_property_key(&arg(args, 0))?;
    let result = match this {
        Value::Object(obj) => obj
            .borrow()
            .get_own(&key)
            .map(|prop| prop.enumerable)
            .unwrap_or(false),
        _ => false,
    };
    Ok(Value::Bool(result))
}

fn install_object(vm: &mut Vm) {
    let ctor = constructor(vm, &vm.builtins.object_proto.clone(), "Object", 1, object_ctor_native);
    let object_ctor = Value::Object(ctor);
    for (name, arity, f) in [
        ("keys", 1u32, object_keys as NativeFn),
        ("values", 1, object_values),
        ("entries", 1, object_entries),
        ("assign", 2, object_assign),
        ("create", 2, object_create),
        ("defineProperty", 3, object_define_property),
        ("getPrototypeOf", 1, object_get_prototype),
        ("setPrototypeOf", 2, object_set_prototype),
        ("getOwnPropertyNames", 1, object_get_own_names),
        ("getOwnPropertyDescriptor", 2, object_get_own_descriptor),
        ("freeze", 1, object_freeze),
        ("isFrozen", 1, object_is_frozen),
        ("is", 2, object_is),
        ("hasOwn", 2, object_has_own),
    ] {
        if let Value::Object(ctor) = &object_ctor {
            ctor.borrow_mut()
                .define_method(name, Value::Object(native_object(vm, name, arity, f)));
        }
    }
    define_global(vm, "Object", object_ctor);
    let proto = vm.builtins.object_proto.clone();
    method(vm, &proto, "toString", 0, object_proto_to_string);
    method(vm, &proto, "toLocaleString", 0, object_proto_to_string);
    method(vm, &proto, "valueOf", 0, object_proto_value_of);
    method(vm, &proto, "hasOwnProperty", 1, object_proto_has_own);
    method(vm, &proto, "isPrototypeOf", 1, object_proto_is_prototype_of);
    method(vm, &proto, "propertyIsEnumerable", 1, object_proto_property_is_enumerable);
}

// ---------------------------------------------------------------- Function

fn function_proto_call(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let this_arg = arg(args, 0);
    let rest: Vec<Value> = if args.len() > 1 { args[1..].to_vec() } else { Vec::new() };
    vm.call_value(this, this_arg, &rest)
}

fn function_proto_apply(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let this_arg = arg(args, 0);
    let list = arg(args, 1);
    let rest = if list.is_nullish() {
        Vec::new()
    } else {
        vm.iterable_values(&list)?
    };
    vm.call_value(this, this_arg, &rest)
}

fn function_proto_bind(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = this.clone();
    if !target.is_callable() {
        return Err(vm.type_error("Function.prototype.bind 的目标不是函数"));
    }
    let bound_this = arg(args, 0);
    let bound_args: Vec<Value> = if args.len() > 1 { args[1..].to_vec() } else { Vec::new() };
    let name = {
        let obj = target.as_object().unwrap();
        let borrowed = obj.borrow();
        match &borrowed.kind {
            ObjKind::Function(func) => format!("bound {}", func.name),
            _ => "bound".to_string(),
        }
    };
    let function = Rc::new(Function {
        name,
        params: Vec::new(),
        body: None,
        closure: None,
        native: None,
        is_arrow: false,
        is_class: false,
        is_derived: false,
        is_async: false,
        is_generator: false,
        bind_name: false,
        home: None,
        arity: 0,
        bound_this: Some(bound_this),
        bound_args,
        bound_target: Some(target),
    });
    let obj = Rc::new(RefCell::new(Object {
        proto: Some(vm.builtins.function_proto.clone()),
        props: Vec::new(),
        kind: ObjKind::Function(function),
        extensible: true,
    }));
    Ok(Value::Object(obj))
}

fn function_proto_to_string(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let _ = vm;
    if let Value::Object(obj) = this {
        let borrowed = obj.borrow();
        if let ObjKind::Function(func) = &borrowed.kind {
            let name = if func.name.is_empty() {
                "anonymous".to_string()
            } else {
                func.name.clone()
            };
            return Ok(Value::from_string(format!("function {name}() {{ [native code] }}")));
        }
    }
    Ok(Value::str("function () { [native code] }"))
}

fn install_function(vm: &mut Vm) {
    let proto = vm.builtins.function_proto.clone();
    method(vm, &proto, "call", 1, function_proto_call);
    method(vm, &proto, "apply", 2, function_proto_apply);
    method(vm, &proto, "bind", 1, function_proto_bind);
    method(vm, &proto, "toString", 0, function_proto_to_string);
    define_global(vm, "Function", Value::Object(proto));
}

// ----------------------------------------------------------------- Boolean

fn boolean_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    construct: bool,
) -> Result<Value, JsError> {
    let flag = arg(args, 0).truthy();
    if construct {
        Ok(make_boxed(
            vm,
            vm.builtins.boolean_proto.clone(),
            Value::Bool(flag),
        ))
    } else {
        Ok(Value::Bool(flag))
    }
}

fn boolean_to_string(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let value = match this {
        Value::Bool(flag) => *flag,
        Value::Object(obj) => {
            let borrowed = obj.borrow();
            match &borrowed.kind {
                ObjKind::Boxed(Value::Bool(flag)) => *flag,
                _ => return Err(vm.type_error("Boolean.prototype.toString 需要布尔值")),
            }
        }
        _ => return Err(vm.type_error("Boolean.prototype.toString 需要布尔值")),
    };
    Ok(Value::str(if value { "true" } else { "false" }))
}

fn boolean_value_of(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    match this {
        Value::Bool(flag) => Ok(Value::Bool(*flag)),
        Value::Object(obj) => {
            let borrowed = obj.borrow();
            match &borrowed.kind {
                ObjKind::Boxed(Value::Bool(flag)) => Ok(Value::Bool(*flag)),
                _ => Err(vm.type_error("Boolean.prototype.valueOf 需要布尔值")),
            }
        }
        _ => Err(vm.type_error("Boolean.prototype.valueOf 需要布尔值")),
    }
}

fn install_boolean(vm: &mut Vm) {
    let proto = vm.builtins.boolean_proto.clone();
    method(vm, &proto, "toString", 0, boolean_to_string);
    method(vm, &proto, "valueOf", 0, boolean_value_of);
    let ctor = constructor(vm, &proto, "Boolean", 1, boolean_ctor);
    define_global(vm, "Boolean", Value::Object(ctor));
}

// ------------------------------------------------------------------ Number

fn number_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    construct: bool,
) -> Result<Value, JsError> {
    let number = if args.is_empty() {
        0.0
    } else {
        vm.to_number(&args[0])?
    };
    if construct {
        Ok(make_boxed(
            vm,
            vm.builtins.number_proto.clone(),
            Value::Number(number),
        ))
    } else {
        Ok(Value::Number(number))
    }
}

fn number_to_string(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let number = this_number(vm, this)?;
    let radix = if args.is_empty() {
        10
    } else {
        let value = vm.to_integer(&args[0])?;
        if value < 2.0 || value > 36.0 {
            return Err(vm.range_error("toString 的进制必须在 2 到 36 之间"));
        }
        value as u32
    };
    let text = numfmt::number_to_radix_string(number, radix)
        .ok_or_else(|| vm.range_error("无效的进制"))?;
    Ok(Value::from_string(text))
}

fn number_to_fixed(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let number = this_number(vm, this)?;
    let digits = if args.is_empty() {
        0.0
    } else {
        vm.to_integer(&args[0])?
    };
    if !(0.0..=100.0).contains(&digits) {
        return Err(vm.range_error("toFixed 的位数必须在 0 到 100 之间"));
    }
    if number.is_nan() {
        return Ok(Value::str("NaN"));
    }
    if number.is_infinite() {
        return Ok(Value::str(if number > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        }));
    }
    let text = format!("{:.*}", digits as usize, number);
    Ok(Value::from_string(text))
}

fn number_value_of(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    match this {
        Value::Number(number) => Ok(Value::Number(*number)),
        Value::Object(obj) => {
            let borrowed = obj.borrow();
            match &borrowed.kind {
                ObjKind::Boxed(Value::Number(number)) => Ok(Value::Number(*number)),
                _ => Err(vm.type_error("Number.prototype.valueOf 需要数字")),
            }
        }
        _ => Err(vm.type_error("Number.prototype.valueOf 需要数字")),
    }
}

fn number_is_nan(
    _vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Number(number) if number.is_nan())))
}

fn number_is_finite(
    _vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Bool(
        matches!(arg(args, 0), Value::Number(number) if number.is_finite()),
    ))
}

fn number_is_integer(
    _vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Bool(
        matches!(arg(args, 0), Value::Number(number) if number.is_finite() && number.fract() == 0.0),
    ))
}

fn number_is_safe_integer(
    _vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Bool(
        matches!(arg(args, 0), Value::Number(number) if number.is_finite() && number.fract() == 0.0 && number.abs() <= 9007199254740991.0),
    ))
}

fn number_parse_int(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = vm.to_string(&arg(args, 0))?;
    let mut trimmed = text.trim_start();
    let mut negative = false;
    if let Some(rest) = trimmed.strip_prefix('-') {
        negative = true;
        trimmed = rest;
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        trimmed = rest;
    }
    let mut radix = if args.len() > 1 && !matches!(arg(args, 1), Value::Undefined) {
        let value = vm.to_integer(&args[1])?;
        if value != 0.0 && !(2.0..=36.0).contains(&value) {
            return Ok(Value::Number(f64::NAN));
        }
        value as u32
    } else {
        0
    };
    if radix == 0 {
        if trimmed.starts_with("0x") || trimmed.starts_with("0X") {
            radix = 16;
            trimmed = &trimmed[2..];
        } else {
            radix = 10;
        }
    } else if radix == 16 && (trimmed.starts_with("0x") || trimmed.starts_with("0X")) {
        trimmed = &trimmed[2..];
    }
    let mut value = 0.0f64;
    let mut digits = 0;
    for c in trimmed.chars() {
        let Some(digit) = c.to_digit(radix) else {
            break;
        };
        value = value * radix as f64 + digit as f64;
        digits += 1;
    }
    if digits == 0 {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(Value::Number(if negative { -value } else { value }))
}

fn number_parse_float(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = vm.to_string(&arg(args, 0))?;
    let trimmed = text.trim_start();
    if trimmed.starts_with("Infinity") || trimmed.starts_with("+Infinity") {
        return Ok(Value::Number(f64::INFINITY));
    }
    if trimmed.starts_with("-Infinity") {
        return Ok(Value::Number(f64::NEG_INFINITY));
    }
    let bytes = trimmed.as_bytes();
    let mut end = 0;
    let mut seen_dot = false;
    let mut seen_digit = false;
    while end < bytes.len() {
        let c = bytes[end] as char;
        if c.is_ascii_digit() {
            seen_digit = true;
            end += 1;
        } else if c == '.' && !seen_dot {
            seen_dot = true;
            end += 1;
        } else if (c == 'e' || c == 'E') && seen_digit {
            let mut probe = end + 1;
            if probe < bytes.len() && (bytes[probe] == b'+' || bytes[probe] == b'-') {
                probe += 1;
            }
            let digit_start = probe;
            while probe < bytes.len() && bytes[probe].is_ascii_digit() {
                probe += 1;
            }
            if probe > digit_start {
                end = probe;
            }
            break;
        } else {
            break;
        }
    }
    if !seen_digit {
        return Ok(Value::Number(f64::NAN));
    }
    match trimmed[..end].parse::<f64>() {
        Ok(value) => Ok(Value::Number(value)),
        Err(_) => Ok(Value::Number(f64::NAN)),
    }
}

fn install_number(vm: &mut Vm) {
    let proto = vm.builtins.number_proto.clone();
    method(vm, &proto, "toString", 1, number_to_string);
    method(vm, &proto, "toFixed", 1, number_to_fixed);
    method(vm, &proto, "valueOf", 0, number_value_of);
    let ctor = constructor(vm, &proto, "Number", 1, number_ctor);
    {
        let mut borrowed = ctor.borrow_mut();
        borrowed.define_method("isNaN", Value::Object(native_object(vm, "isNaN", 1, number_is_nan)));
        borrowed.define_method("isFinite", Value::Object(native_object(vm, "isFinite", 1, number_is_finite)));
        borrowed.define_method("isInteger", Value::Object(native_object(vm, "isInteger", 1, number_is_integer)));
        borrowed.define_method("isSafeInteger", Value::Object(native_object(vm, "isSafeInteger", 1, number_is_safe_integer)));
        borrowed.define_method("parseInt", Value::Object(native_object(vm, "parseInt", 2, number_parse_int)));
        borrowed.define_method("parseFloat", Value::Object(native_object(vm, "parseFloat", 1, number_parse_float)));
        borrowed.define(Prop::method("MAX_VALUE", Value::Number(f64::MAX)));
        borrowed.define(Prop::method("MIN_VALUE", Value::Number(5e-324)));
        borrowed.define(Prop::method("MAX_SAFE_INTEGER", Value::Number(9007199254740991.0)));
        borrowed.define(Prop::method("MIN_SAFE_INTEGER", Value::Number(-9007199254740991.0)));
        borrowed.define(Prop::method("EPSILON", Value::Number(f64::EPSILON)));
        borrowed.define(Prop::method("POSITIVE_INFINITY", Value::Number(f64::INFINITY)));
        borrowed.define(Prop::method("NEGATIVE_INFINITY", Value::Number(f64::NEG_INFINITY)));
        borrowed.define(Prop::method("NaN", Value::Number(f64::NAN)));
    }
    define_global(vm, "Number", Value::Object(ctor));
}

// -------------------------------------------------------------------- Math

static RANDOM_STATE: AtomicU64 = AtomicU64::new(0x9e3779b97f4a7c15);

fn math_unary(
    vm: &mut Vm,
    args: &[Value],
    f: fn(f64) -> f64,
) -> Result<Value, JsError> {
    let value = vm.to_number(&arg(args, 0))?;
    Ok(Value::Number(f(value)))
}

macro_rules! math_fn {
    ($name:ident, $f:expr) => {
        fn $name(
            vm: &mut Vm,
            _this: &Value,
            args: &[Value],
            _construct: bool,
        ) -> Result<Value, JsError> {
            math_unary(vm, args, $f)
        }
    };
}

math_fn!(math_abs, |x| x.abs());
math_fn!(math_floor, |x| x.floor());
math_fn!(math_ceil, |x| x.ceil());
math_fn!(math_trunc, |x| x.trunc());
math_fn!(math_sqrt, |x| x.sqrt());
math_fn!(math_cbrt, |x| x.cbrt());
math_fn!(math_sin, |x| x.sin());
math_fn!(math_cos, |x| x.cos());
math_fn!(math_tan, |x| x.tan());
math_fn!(math_asin, |x| x.asin());
math_fn!(math_acos, |x| x.acos());
math_fn!(math_atan, |x| x.atan());
math_fn!(math_log, |x| x.ln());
math_fn!(math_log2, |x| x.log2());
math_fn!(math_log10, |x| x.log10());
math_fn!(math_exp, |x| x.exp());
math_fn!(math_sign, |x| if x > 0.0 {
    1.0
} else if x < 0.0 {
    -1.0
} else {
    x
});

fn math_round(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let value = vm.to_number(&arg(args, 0))?;
    let result = if value.is_nan() || value.is_infinite() || value == 0.0 {
        value
    } else if value > 0.0 && value < 0.5 {
        0.0
    } else if value < 0.0 && value >= -0.5 {
        -0.0
    } else {
        (value + 0.5).floor()
    };
    Ok(Value::Number(result))
}

fn math_pow(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let base = vm.to_number(&arg(args, 0))?;
    let exponent = vm.to_number(&arg(args, 1))?;
    Ok(Value::Number(js_pow_number(base, exponent)))
}

fn js_pow_number(base: f64, exponent: f64) -> f64 {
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

fn math_atan2(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let y = vm.to_number(&arg(args, 0))?;
    let x = vm.to_number(&arg(args, 1))?;
    Ok(Value::Number(y.atan2(x)))
}

fn math_min(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut result = f64::INFINITY;
    for value in args {
        let number = vm.to_number(value)?;
        if number.is_nan() {
            return Ok(Value::Number(f64::NAN));
        }
        if number < result || (number == 0.0 && result == 0.0 && number.is_sign_negative()) {
            result = number;
        }
    }
    Ok(Value::Number(result))
}

fn math_max(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut result = f64::NEG_INFINITY;
    for value in args {
        let number = vm.to_number(value)?;
        if number.is_nan() {
            return Ok(Value::Number(f64::NAN));
        }
        if number > result || (number == 0.0 && result == 0.0 && number.is_sign_positive()) {
            result = number;
        }
    }
    Ok(Value::Number(result))
}

fn math_random(
    _vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut state = RANDOM_STATE.load(Ordering::Relaxed);
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    RANDOM_STATE.store(state, Ordering::Relaxed);
    let fraction = (state >> 11) as f64 / (1u64 << 53) as f64;
    Ok(Value::Number(fraction))
}

fn math_imul(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let a = vm.to_int32(&arg(args, 0))?;
    let b = vm.to_int32(&arg(args, 1))?;
    Ok(Value::Number(a.wrapping_mul(b) as f64))
}

fn math_clz32(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let value = vm.to_uint32(&arg(args, 0))?;
    Ok(Value::Number(value.leading_zeros() as f64))
}

fn install_math(vm: &mut Vm) {
    let math = vm.new_object();
    for (name, arity, f) in [
        ("abs", 1u32, math_abs as NativeFn),
        ("floor", 1, math_floor),
        ("ceil", 1, math_ceil),
        ("round", 1, math_round),
        ("trunc", 1, math_trunc),
        ("sqrt", 1, math_sqrt),
        ("cbrt", 1, math_cbrt),
        ("pow", 2, math_pow),
        ("atan2", 2, math_atan2),
        ("min", 2, math_min),
        ("max", 2, math_max),
        ("random", 0, math_random),
        ("sin", 1, math_sin),
        ("cos", 1, math_cos),
        ("tan", 1, math_tan),
        ("asin", 1, math_asin),
        ("acos", 1, math_acos),
        ("atan", 1, math_atan),
        ("log", 1, math_log),
        ("log2", 1, math_log2),
        ("log10", 1, math_log10),
        ("exp", 1, math_exp),
        ("sign", 1, math_sign),
        ("imul", 2, math_imul),
        ("clz32", 1, math_clz32),
    ] {
        math.borrow_mut()
            .define_method(name, Value::Object(native_object(vm, name, arity, f)));
    }
    {
        let mut borrowed = math.borrow_mut();
        borrowed.define(Prop::method("PI", Value::Number(core::f64::consts::PI)));
        borrowed.define(Prop::method("E", Value::Number(core::f64::consts::E)));
        borrowed.define(Prop::method("LN2", Value::Number(core::f64::consts::LN_2)));
        borrowed.define(Prop::method("LN10", Value::Number(core::f64::consts::LN_10)));
        borrowed.define(Prop::method("LOG2E", Value::Number(core::f64::consts::LOG2_E)));
        borrowed.define(Prop::method("LOG10E", Value::Number(core::f64::consts::LOG10_E)));
        borrowed.define(Prop::method("SQRT2", Value::Number(core::f64::consts::SQRT_2)));
        borrowed.define(Prop::method("SQRT1_2", Value::Number(core::f64::consts::FRAC_1_SQRT_2)));
    }
    define_global(vm, "Math", Value::Object(math));
}

// ------------------------------------------------------------------- Array

fn array_ctor_native(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if args.len() == 1 {
        if let Value::Number(number) = args[0] {
            if number >= 0.0 && number.fract() == 0.0 && number < 4294967296.0 {
                return Ok(vm.new_array(vec![Value::Hole; number as usize]));
            }
            return Err(vm.range_error("无效的数组长度"));
        }
    }
    Ok(vm.new_array(args.to_vec()))
}

fn array_is_array(
    _vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Bool(matches!(
        arg(args, 0),
        Value::Object(obj) if obj.borrow().is_array()
    )))
}

fn array_of(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(vm.new_array(args.to_vec()))
}

fn array_from(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let source = arg(args, 0);
    let values = if let Value::Object(obj) = &source {
        let iterable = {
            let borrowed = obj.borrow();
            matches!(
                borrowed.kind,
                ObjKind::Array(_) | ObjKind::Arguments(_) | ObjKind::Set(_) | ObjKind::Map(_) | ObjKind::Iterator(_)
            )
        };
        if iterable {
            vm.iterable_values(&source)?
        } else {
            let length = length_of(vm, &source)?;
            let mut out = Vec::with_capacity(length);
            for index in 0..length {
                let key = numfmt::number_to_string(index as f64);
                out.push(vm.get_property(&source, &key)?);
            }
            out
        }
    } else if matches!(source, Value::Str(_)) {
        vm.iterable_values(&source)?
    } else {
        Vec::new()
    };
    let mapper = arg(args, 1);
    if mapper.is_callable() {
        let this_arg = arg(args, 2);
        let mut mapped = Vec::with_capacity(values.len());
        for (index, value) in values.into_iter().enumerate() {
            let result = vm.call_value(
                &mapper,
                this_arg.clone(),
                &[value, Value::Number(index as f64)],
            )?;
            mapped.push(result);
        }
        return Ok(vm.new_array(mapped));
    }
    Ok(vm.new_array(values))
}

fn array_push(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut length = length_of(vm, this)?;
    for value in args {
        let key = numfmt::number_to_string(length as f64);
        vm.set_property(this, &key, value.clone())?;
        length += 1;
    }
    vm.set_property(this, "length", Value::Number(length as f64))?;
    Ok(Value::Number(length as f64))
}

fn array_pop(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    if length == 0 {
        return Ok(Value::Undefined);
    }
    let key = numfmt::number_to_string((length - 1) as f64);
    let value = vm.get_property(this, &key)?;
    vm.set_property(this, "length", Value::Number((length - 1) as f64))?;
    Ok(value)
}

fn array_shift(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    if length == 0 {
        return Ok(Value::Undefined);
    }
    let first = vm.get_property(this, "0")?;
    for index in 1..length {
        let from = numfmt::number_to_string(index as f64);
        let to = numfmt::number_to_string((index - 1) as f64);
        let value = vm.get_property(this, &from)?;
        vm.set_property(this, &to, value)?;
    }
    vm.set_property(this, "length", Value::Number((length - 1) as f64))?;
    Ok(first)
}

fn array_unshift(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    let count = args.len();
    for index in (0..length).rev() {
        let from = numfmt::number_to_string(index as f64);
        let to = numfmt::number_to_string((index + count) as f64);
        let value = vm.get_property(this, &from)?;
        vm.set_property(this, &to, value)?;
    }
    for (index, value) in args.iter().enumerate() {
        let key = numfmt::number_to_string(index as f64);
        vm.set_property(this, &key, value.clone())?;
    }
    let new_length = length + count;
    vm.set_property(this, "length", Value::Number(new_length as f64))?;
    Ok(Value::Number(new_length as f64))
}

fn normalize_index(index: f64, length: usize) -> usize {
    if index.is_nan() {
        return 0;
    }
    if index < 0.0 {
        let from_end = length as f64 + index;
        if from_end < 0.0 {
            0
        } else {
            from_end as usize
        }
    } else if index > length as f64 {
        length
    } else {
        index as usize
    }
}

fn array_slice(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    let start = if args.is_empty() {
        0
    } else {
        normalize_index(vm.to_integer(&args[0])?, length)
    };
    let end = if args.len() < 2 || matches!(arg(args, 1), Value::Undefined) {
        length
    } else {
        normalize_index(vm.to_integer(&args[1])?, length)
    };
    let mut out = Vec::new();
    for index in start..end {
        let key = numfmt::number_to_string(index as f64);
        out.push(vm.get_property(this, &key)?);
    }
    Ok(vm.new_array(out))
}

fn array_splice(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    let start = if args.is_empty() {
        0
    } else {
        normalize_index(vm.to_integer(&args[0])?, length)
    };
    let delete_count = if args.len() < 2 {
        length - start
    } else {
        let count = vm.to_integer(&args[1])?;
        if count < 0.0 {
            0
        } else {
            (count as usize).min(length - start)
        }
    };
    let items: Vec<Value> = if args.len() > 2 { args[2..].to_vec() } else { Vec::new() };
    let mut removed = Vec::with_capacity(delete_count);
    for index in start..start + delete_count {
        let key = numfmt::number_to_string(index as f64);
        removed.push(vm.get_property(this, &key)?);
    }
    let tail: Vec<Value> = (start + delete_count..length)
        .map(|index| {
            let key = numfmt::number_to_string(index as f64);
            vm.get_property(this, &key)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut new_length = start + items.len();
    for (offset, value) in items.into_iter().enumerate() {
        let key = numfmt::number_to_string((start + offset) as f64);
        vm.set_property(this, &key, value)?;
    }
    for value in tail {
        let key = numfmt::number_to_string(new_length as f64);
        vm.set_property(this, &key, value)?;
        new_length += 1;
    }
    vm.set_property(this, "length", Value::Number(new_length as f64))?;
    Ok(vm.new_array(removed))
}

fn array_concat(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut out = Vec::new();
    let length = length_of(vm, this)?;
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        out.push(vm.get_property(this, &key)?);
    }
    for value in args {
        let is_array = matches!(value, Value::Object(obj) if obj.borrow().is_array());
        if is_array {
            let length = length_of(vm, value)?;
            for index in 0..length {
                let key = numfmt::number_to_string(index as f64);
                out.push(vm.get_property(value, &key)?);
            }
        } else {
            out.push(value.clone());
        }
    }
    Ok(vm.new_array(out))
}

fn array_join(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let separator = if args.is_empty() || matches!(arg(args, 0), Value::Undefined) {
        ",".to_string()
    } else {
        vm.to_string(&args[0])?
    };
    let length = length_of(vm, this)?;
    let mut parts = Vec::with_capacity(length);
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        let value = vm.get_property(this, &key)?;
        if value.is_nullish() {
            parts.push(String::new());
        } else {
            parts.push(vm.to_string(&value)?);
        }
    }
    Ok(Value::from_string(parts.join(&separator)))
}

fn array_reverse(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    for index in 0..length / 2 {
        let other = length - 1 - index;
        let a_key = numfmt::number_to_string(index as f64);
        let b_key = numfmt::number_to_string(other as f64);
        let a = vm.get_property(this, &a_key)?;
        let b = vm.get_property(this, &b_key)?;
        vm.set_property(this, &a_key, b)?;
        vm.set_property(this, &b_key, a)?;
    }
    Ok(this.clone())
}

fn array_sort(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    let compare = arg(args, 0);
    let mut values = Vec::with_capacity(length);
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        values.push(vm.get_property(this, &key)?);
    }
    // Stable insertion sort; comparator calls are fallible.
    for i in 1..values.len() {
        let mut j = i;
        while j > 0 {
            let ordering = if compare.is_callable() {
                let result = vm.call_value(
                    &compare,
                    Value::Undefined,
                    &[values[j - 1].clone(), values[j].clone()],
                )?;
                let number = vm.to_number(&result)?;
                if number > 0.0 {
                    1
                } else if number < 0.0 {
                    -1
                } else {
                    0
                }
            } else {
                default_sort_compare(vm, &values[j - 1], &values[j])?
            };
            if ordering > 0 {
                values.swap(j - 1, j);
                j -= 1;
            } else {
                break;
            }
        }
    }
    for (index, value) in values.into_iter().enumerate() {
        let key = numfmt::number_to_string(index as f64);
        vm.set_property(this, &key, value)?;
    }
    Ok(this.clone())
}

fn default_sort_compare(vm: &mut Vm, a: &Value, b: &Value) -> Result<i32, JsError> {
    let a_undefined = matches!(a, Value::Undefined | Value::Hole);
    let b_undefined = matches!(b, Value::Undefined | Value::Hole);
    if a_undefined && b_undefined {
        return Ok(0);
    }
    if a_undefined {
        return Ok(1);
    }
    if b_undefined {
        return Ok(-1);
    }
    let a_text = vm.to_string(a)?;
    let b_text = vm.to_string(b)?;
    Ok(match a_text.cmp(&b_text) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    })
}

fn array_index_of(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let search = arg(args, 0);
    let length = length_of(vm, this)?;
    let from = if args.len() > 1 {
        normalize_index(vm.to_integer(&args[1])?, length)
    } else {
        0
    };
    for index in from..length {
        let key = numfmt::number_to_string(index as f64);
        if element_present(vm, this, &key) {
            let value = vm.get_property(this, &key)?;
            if value.strict_eq(&search) {
                return Ok(Value::Number(index as f64));
            }
        }
    }
    Ok(Value::Number(-1.0))
}

fn array_last_index_of(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let search = arg(args, 0);
    let length = length_of(vm, this)?;
    if length == 0 {
        return Ok(Value::Number(-1.0));
    }
    let mut index = if args.len() > 1 {
        let from = vm.to_integer(&args[1])?;
        if from < 0.0 {
            let candidate = length as f64 + from;
            if candidate < 0.0 {
                return Ok(Value::Number(-1.0));
            }
            candidate as usize
        } else if from >= length as f64 {
            length - 1
        } else {
            from as usize
        }
    } else {
        length - 1
    };
    loop {
        let key = numfmt::number_to_string(index as f64);
        if element_present(vm, this, &key) {
            let value = vm.get_property(this, &key)?;
            if value.strict_eq(&search) {
                return Ok(Value::Number(index as f64));
            }
        }
        if index == 0 {
            break;
        }
        index -= 1;
    }
    Ok(Value::Number(-1.0))
}

fn array_includes(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let search = arg(args, 0);
    let length = length_of(vm, this)?;
    let from = if args.len() > 1 {
        normalize_index(vm.to_integer(&args[1])?, length)
    } else {
        0
    };
    for index in from..length {
        let key = numfmt::number_to_string(index as f64);
        let value = vm.get_property(this, &key)?;
        if value.same_value_zero(&search) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn element_present(vm: &mut Vm, target: &Value, key: &str) -> bool {
    let _ = vm;
    match target {
        Value::Object(obj) => {
            let borrowed = obj.borrow();
            if let Some(index) = array_index(key) {
                match &borrowed.kind {
                    ObjKind::Array(values) | ObjKind::Arguments(values) => {
                        return matches!(values.get(index), Some(value) if !matches!(value, Value::Hole));
                    }
                    _ => {}
                }
            }
            borrowed.get_own(key).is_some()
        }
        _ => false,
    }
}

fn array_map(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Array.prototype.map 需要函数"));
    }
    let this_arg = arg(args, 1);
    let length = length_of(vm, this)?;
    let mut out = vec![Value::Hole; length];
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        if !element_present(vm, this, &key) {
            continue;
        }
        let value = vm.get_property(this, &key)?;
        let mapped = vm.call_value(
            &callback,
            this_arg.clone(),
            &[value, Value::Number(index as f64), this.clone()],
        )?;
        out[index] = mapped;
    }
    Ok(vm.new_array(out))
}

fn array_filter(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Array.prototype.filter 需要函数"));
    }
    let this_arg = arg(args, 1);
    let length = length_of(vm, this)?;
    let mut out = Vec::new();
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        if !element_present(vm, this, &key) {
            continue;
        }
        let value = vm.get_property(this, &key)?;
        let keep = vm.call_value(
            &callback,
            this_arg.clone(),
            &[value.clone(), Value::Number(index as f64), this.clone()],
        )?;
        if keep.truthy() {
            out.push(value);
        }
    }
    Ok(vm.new_array(out))
}

fn array_for_each(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Array.prototype.forEach 需要函数"));
    }
    let this_arg = arg(args, 1);
    let length = length_of(vm, this)?;
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        if !element_present(vm, this, &key) {
            continue;
        }
        let value = vm.get_property(this, &key)?;
        vm.call_value(
            &callback,
            this_arg.clone(),
            &[value, Value::Number(index as f64), this.clone()],
        )?;
    }
    Ok(Value::Undefined)
}

fn array_reduce_impl(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    right: bool,
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Array.prototype.reduce 需要函数"));
    }
    let length = length_of(vm, this)?;
    let indices: Vec<usize> = if right {
        (0..length).rev().collect()
    } else {
        (0..length).collect()
    };
    let mut accumulator = if args.len() > 1 {
        Some(args[1].clone())
    } else {
        None
    };
    for index in indices {
        let key = numfmt::number_to_string(index as f64);
        if !element_present(vm, this, &key) {
            continue;
        }
        let value = vm.get_property(this, &key)?;
        match &accumulator {
            None => accumulator = Some(value),
            Some(acc) => {
                let next = vm.call_value(
                    &callback,
                    Value::Undefined,
                    &[acc.clone(), value, Value::Number(index as f64), this.clone()],
                )?;
                accumulator = Some(next);
            }
        }
    }
    match accumulator {
        Some(value) => Ok(value),
        None => Err(vm.type_error("空数组没有初始值不能 reduce")),
    }
}

fn array_reduce(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    array_reduce_impl(vm, this, args, false)
}

fn array_reduce_right(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    array_reduce_impl(vm, this, args, true)
}

fn array_some(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Array.prototype.some 需要函数"));
    }
    let this_arg = arg(args, 1);
    let length = length_of(vm, this)?;
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        if !element_present(vm, this, &key) {
            continue;
        }
        let value = vm.get_property(this, &key)?;
        let result = vm.call_value(
            &callback,
            this_arg.clone(),
            &[value, Value::Number(index as f64), this.clone()],
        )?;
        if result.truthy() {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn array_every(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Array.prototype.every 需要函数"));
    }
    let this_arg = arg(args, 1);
    let length = length_of(vm, this)?;
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        if !element_present(vm, this, &key) {
            continue;
        }
        let value = vm.get_property(this, &key)?;
        let result = vm.call_value(
            &callback,
            this_arg.clone(),
            &[value, Value::Number(index as f64), this.clone()],
        )?;
        if !result.truthy() {
            return Ok(Value::Bool(false));
        }
    }
    Ok(Value::Bool(true))
}

fn array_find_impl(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    return_index: bool,
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Array.prototype.find 需要函数"));
    }
    let this_arg = arg(args, 1);
    let length = length_of(vm, this)?;
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        let value = vm.get_property(this, &key)?;
        let result = vm.call_value(
            &callback,
            this_arg.clone(),
            &[value.clone(), Value::Number(index as f64), this.clone()],
        )?;
        if result.truthy() {
            return Ok(if return_index {
                Value::Number(index as f64)
            } else {
                value
            });
        }
    }
    Ok(if return_index {
        Value::Number(-1.0)
    } else {
        Value::Undefined
    })
}

fn array_find(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    array_find_impl(vm, this, args, false)
}

fn array_find_index(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    array_find_impl(vm, this, args, true)
}

fn flatten_into(values: &[Value], depth: usize, out: &mut Vec<Value>) {
    for value in values {
        if depth > 0 {
            if let Value::Object(obj) = value {
                let nested = {
                    let borrowed = obj.borrow();
                    match &borrowed.kind {
                        ObjKind::Array(inner) => Some(inner.clone()),
                        _ => None,
                    }
                };
                if let Some(inner) = nested {
                    flatten_into(&inner, depth - 1, out);
                    continue;
                }
            }
        }
        if !matches!(value, Value::Hole) {
            out.push(value.clone());
        }
    }
}

fn array_flat(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let depth = if args.is_empty() || matches!(arg(args, 0), Value::Undefined) {
        1usize
    } else {
        let value = vm.to_integer(&args[0])?;
        if value < 0.0 { 0 } else { value as usize }
    };
    let length = length_of(vm, this)?;
    let mut values = Vec::with_capacity(length);
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        if element_present(vm, this, &key) {
            values.push(vm.get_property(this, &key)?);
        }
    }
    let mut out = Vec::new();
    flatten_into(&values, depth, &mut out);
    Ok(vm.new_array(out))
}

fn array_flat_map(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mapped = array_map(vm, this, args, false)?;
    array_flat(vm, &mapped, &[Value::Number(1.0)], false)
}

fn array_fill(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    let length = length_of(vm, this)?;
    let start = if args.len() > 1 {
        normalize_index(vm.to_integer(&args[1])?, length)
    } else {
        0
    };
    let end = if args.len() > 2 && !matches!(arg(args, 2), Value::Undefined) {
        normalize_index(vm.to_integer(&args[2])?, length)
    } else {
        length
    };
    for index in start..end {
        let key = numfmt::number_to_string(index as f64);
        vm.set_property(this, &key, value.clone())?;
    }
    Ok(this.clone())
}

fn array_at(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    let mut index = vm.to_integer(&arg(args, 0))?;
    if index < 0.0 {
        index += length as f64;
    }
    if index < 0.0 || index >= length as f64 {
        return Ok(Value::Undefined);
    }
    let key = numfmt::number_to_string(index);
    vm.get_property(this, &key)
}

fn array_keys(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    let values: Vec<Value> = (0..length).map(|index| Value::Number(index as f64)).collect();
    Ok(vm.new_iterator(IteratorState::Indexed { values, index: 0 }))
}

fn array_values(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    let mut values = Vec::with_capacity(length);
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        values.push(vm.get_property(this, &key)?);
    }
    Ok(vm.new_iterator(IteratorState::Indexed { values, index: 0 }))
}

fn array_entries(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let length = length_of(vm, this)?;
    let mut pairs = Vec::with_capacity(length);
    for index in 0..length {
        let key = numfmt::number_to_string(index as f64);
        let value = vm.get_property(this, &key)?;
        pairs.push((Value::Number(index as f64), value));
    }
    Ok(vm.new_iterator(IteratorState::Entries { pairs, index: 0 }))
}

fn array_to_string(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    array_join(vm, this, &[], false)
}

fn install_array(vm: &mut Vm) {
    let proto = vm.builtins.array_proto.clone();
    let ctor = constructor(vm, &proto, "Array", 1, array_ctor_native);
    {
        let mut borrowed = ctor.borrow_mut();
        borrowed.define_method("isArray", Value::Object(native_object(vm, "isArray", 1, array_is_array)));
        borrowed.define_method("from", Value::Object(native_object(vm, "from", 1, array_from)));
        borrowed.define_method("of", Value::Object(native_object(vm, "of", 0, array_of)));
    }
    define_global(vm, "Array", Value::Object(ctor));
    for (name, arity, f) in [
        ("push", 1u32, array_push as NativeFn),
        ("pop", 0, array_pop),
        ("shift", 0, array_shift),
        ("unshift", 1, array_unshift),
        ("slice", 2, array_slice),
        ("splice", 2, array_splice),
        ("concat", 1, array_concat),
        ("join", 1, array_join),
        ("reverse", 0, array_reverse),
        ("sort", 1, array_sort),
        ("indexOf", 1, array_index_of),
        ("lastIndexOf", 1, array_last_index_of),
        ("includes", 1, array_includes),
        ("map", 1, array_map),
        ("filter", 1, array_filter),
        ("forEach", 1, array_for_each),
        ("reduce", 1, array_reduce),
        ("reduceRight", 1, array_reduce_right),
        ("some", 1, array_some),
        ("every", 1, array_every),
        ("find", 1, array_find),
        ("findIndex", 1, array_find_index),
        ("flat", 0, array_flat),
        ("flatMap", 1, array_flat_map),
        ("fill", 1, array_fill),
        ("at", 1, array_at),
        ("keys", 0, array_keys),
        ("values", 0, array_values),
        ("entries", 0, array_entries),
        ("toString", 0, array_to_string),
    ] {
        method(vm, &proto, name, arity, f);
    }
}

// ------------------------------------------------------------------ String

fn string_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    construct: bool,
) -> Result<Value, JsError> {
    let text = if args.is_empty() {
        String::new()
    } else {
        vm.to_string(&args[0])?
    };
    if construct {
        Ok(make_boxed(
            vm,
            vm.builtins.string_proto.clone(),
            Value::from_string(text),
        ))
    } else {
        Ok(Value::from_string(text))
    }
}

fn string_from_char_code(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut units = Vec::with_capacity(args.len());
    for value in args {
        let number = vm.to_number(value)?;
        if !number.is_nan() {
            units.push((number as i64 & 0xffff) as u16);
        }
    }
    Ok(Value::from_string(String::from_utf16_lossy(&units)))
}

fn string_from_code_point(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut out = String::new();
    for value in args {
        let number = vm.to_number(value)?;
        if number >= 0.0 && number <= 0x10ffff as f64 && number.fract() == 0.0 {
            if let Some(c) = char::from_u32(number as u32) {
                out.push(c);
            }
        }
    }
    Ok(Value::from_string(out))
}

fn string_chars(vm: &mut Vm, this: &Value) -> Result<Vec<char>, JsError> {
    Ok(this_string(vm, this)?.chars().collect())
}

fn string_char_at(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let chars = string_chars(vm, this)?;
    let index = vm.to_integer(&arg(args, 0))?;
    if index < 0.0 || index >= chars.len() as f64 {
        return Ok(Value::str(""));
    }
    Ok(Value::from_string(chars[index as usize].to_string()))
}

fn string_char_code_at(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let chars = string_chars(vm, this)?;
    let index = vm.to_integer(&arg(args, 0))?;
    if index < 0.0 || index >= chars.len() as f64 {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(Value::Number(chars[index as usize] as u32 as f64))
}

fn string_at(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let chars = string_chars(vm, this)?;
    let mut index = vm.to_integer(&arg(args, 0))?;
    if index < 0.0 {
        index += chars.len() as f64;
    }
    if index < 0.0 || index >= chars.len() as f64 {
        return Ok(Value::Undefined);
    }
    Ok(Value::from_string(chars[index as usize].to_string()))
}

fn find_chars(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(haystack.len()));
    }
    if needle.len() > haystack.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    let mut index = from.min(haystack.len());
    while index <= last {
        if haystack[index..index + needle.len()] == *needle {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn string_index_of(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let haystack = string_chars(vm, this)?;
    let needle: Vec<char> = vm.to_string(&arg(args, 0))?.chars().collect();
    let from = if args.len() > 1 {
        let value = vm.to_integer(&args[1])?;
        if value < 0.0 { 0 } else { value as usize }
    } else {
        0
    };
    match find_chars(&haystack, &needle, from) {
        Some(index) => Ok(Value::Number(index as f64)),
        None => Ok(Value::Number(-1.0)),
    }
}

fn string_last_index_of(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let haystack = string_chars(vm, this)?;
    let needle: Vec<char> = vm.to_string(&arg(args, 0))?.chars().collect();
    let from = if args.len() > 1 {
        let value = vm.to_integer(&args[1])?;
        if value.is_nan() {
            haystack.len()
        } else if value < 0.0 {
            0
        } else {
            (value as usize).min(haystack.len())
        }
    } else {
        haystack.len()
    };
    if needle.is_empty() {
        return Ok(Value::Number(from as f64));
    }
    if needle.len() > haystack.len() {
        return Ok(Value::Number(-1.0));
    }
    let mut index = from.min(haystack.len() - needle.len());
    loop {
        if haystack[index..index + needle.len()] == needle[..] {
            return Ok(Value::Number(index as f64));
        }
        if index == 0 {
            break;
        }
        index -= 1;
    }
    Ok(Value::Number(-1.0))
}

fn string_includes(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let result = string_index_of(vm, this, args, false)?;
    Ok(Value::Bool(matches!(result, Value::Number(n) if n >= 0.0)))
}

fn string_starts_with(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let haystack = string_chars(vm, this)?;
    let needle: Vec<char> = vm.to_string(&arg(args, 0))?.chars().collect();
    let position = if args.len() > 1 {
        let value = vm.to_integer(&args[1])?;
        if value < 0.0 { 0 } else { value as usize }
    } else {
        0
    };
    if position + needle.len() > haystack.len() {
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(haystack[position..position + needle.len()] == needle[..]))
}

fn string_ends_with(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let haystack = string_chars(vm, this)?;
    let needle: Vec<char> = vm.to_string(&arg(args, 0))?.chars().collect();
    let end = if args.len() > 1 && !matches!(arg(args, 1), Value::Undefined) {
        let value = vm.to_integer(&args[1])?;
        if value < 0.0 {
            0
        } else {
            (value as usize).min(haystack.len())
        }
    } else {
        haystack.len()
    };
    if needle.len() > end {
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(haystack[end - needle.len()..end] == needle[..]))
}

fn slice_chars(chars: &[char], start: f64, end: f64) -> String {
    let length = chars.len() as f64;
    let normalize = |value: f64| -> usize {
        if value.is_nan() {
            0
        } else if value < 0.0 {
            (length + value).max(0.0) as usize
        } else {
            value.min(length) as usize
        }
    };
    let start = normalize(start);
    let end = normalize(end);
    if start >= end {
        return String::new();
    }
    chars[start..end].iter().collect()
}

fn string_slice(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let chars = string_chars(vm, this)?;
    let start = if args.is_empty() {
        0.0
    } else {
        vm.to_integer(&args[0])?
    };
    let end = if args.len() < 2 || matches!(arg(args, 1), Value::Undefined) {
        chars.len() as f64
    } else {
        vm.to_integer(&args[1])?
    };
    Ok(Value::from_string(slice_chars(&chars, start, end)))
}

fn string_substring(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let chars = string_chars(vm, this)?;
    let length = chars.len() as f64;
    let mut start = if args.is_empty() {
        0.0
    } else {
        vm.to_integer(&args[0])?
    };
    let mut end = if args.len() < 2 || matches!(arg(args, 1), Value::Undefined) {
        length
    } else {
        vm.to_integer(&args[1])?
    };
    start = start.clamp(0.0, length);
    end = end.clamp(0.0, length);
    if start > end {
        core::mem::swap(&mut start, &mut end);
    }
    Ok(Value::from_string(
        chars[start as usize..end as usize].iter().collect(),
    ))
}

fn string_substr(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let chars = string_chars(vm, this)?;
    let length = chars.len() as f64;
    let mut start = if args.is_empty() {
        0.0
    } else {
        vm.to_integer(&args[0])?
    };
    if start < 0.0 {
        start = (length + start).max(0.0);
    }
    let count = if args.len() < 2 || matches!(arg(args, 1), Value::Undefined) {
        length - start
    } else {
        vm.to_integer(&args[1])?.max(0.0)
    };
    let end = (start + count).min(length);
    if start >= end {
        return Ok(Value::str(""));
    }
    Ok(Value::from_string(
        chars[start as usize..end as usize].iter().collect(),
    ))
}

fn string_to_upper(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    Ok(Value::from_string(text.to_uppercase()))
}

fn string_to_lower(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    Ok(Value::from_string(text.to_lowercase()))
}

fn string_trim(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    Ok(Value::from_string(text.trim().to_string()))
}

fn string_trim_start(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    Ok(Value::from_string(text.trim_start().to_string()))
}

fn string_trim_end(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    Ok(Value::from_string(text.trim_end().to_string()))
}

fn string_concat(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut text = this_string(vm, this)?;
    for value in args {
        text.push_str(&vm.to_string(value)?);
    }
    Ok(Value::from_string(text))
}

fn string_repeat(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    let count = vm.to_integer(&arg(args, 0))?;
    if count < 0.0 || count.is_infinite() {
        return Err(vm.range_error("repeat 次数无效"));
    }
    let count = count as usize;
    if text.len().saturating_mul(count) > 10_000_000 {
        return Err(vm.range_error("repeat 结果过大"));
    }
    Ok(Value::from_string(text.repeat(count)))
}

fn string_pad(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    start: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    let target = vm.to_integer(&arg(args, 0))?;
    let target = if target < 0.0 { 0 } else { target as usize };
    let length = text.chars().count();
    if target <= length {
        return Ok(Value::from_string(text));
    }
    let pad_text = if args.len() > 1 && !matches!(arg(args, 1), Value::Undefined) {
        vm.to_string(&args[1])?
    } else {
        " ".to_string()
    };
    let pad_chars: Vec<char> = pad_text.chars().collect();
    if pad_chars.is_empty() {
        return Ok(Value::from_string(text));
    }
    let needed = target - length;
    let mut padding = String::new();
    for index in 0..needed {
        padding.push(pad_chars[index % pad_chars.len()]);
    }
    if start {
        Ok(Value::from_string(format!("{padding}{text}")))
    } else {
        Ok(Value::from_string(format!("{text}{padding}")))
    }
}

fn string_pad_start(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    string_pad(vm, this, args, true)
}

fn string_pad_end(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    string_pad(vm, this, args, false)
}

fn regex_from_value(value: &Value) -> Option<(Rc<crate::regex::Regex>, ObjRef)> {
    if let Value::Object(obj) = value {
        let borrowed = obj.borrow();
        if let ObjKind::RegExp(regex) = &borrowed.kind {
            return Some((regex.clone(), obj.clone()));
        }
    }
    None
}

fn make_regexp(vm: &mut Vm, pattern: &str, flags: &str) -> Result<Value, JsError> {
    let regex = crate::regex::Regex::compile(pattern, flags)
        .map_err(|message| vm.syntax_error(&message))?;
    let obj = Rc::new(RefCell::new(Object {
        proto: Some(vm.builtins.regexp_proto.clone()),
        props: Vec::new(),
        kind: ObjKind::RegExp(Rc::new(regex.clone())),
        extensible: true,
    }));
    {
        let mut borrowed = obj.borrow_mut();
        borrowed.define_data("lastIndex", Value::Number(0.0));
        borrowed.define_method("source", Value::from_string(regex.source.clone()));
        borrowed.define_method("flags", Value::from_string(regex.flags.clone()));
        borrowed.define_method("global", Value::Bool(regex.global));
        borrowed.define_method("ignoreCase", Value::Bool(flags.contains('i')));
        borrowed.define_method("multiline", Value::Bool(flags.contains('m')));
        borrowed.define_method("dotAll", Value::Bool(flags.contains('s')));
        borrowed.define_method("sticky", Value::Bool(regex.sticky));
    }
    Ok(Value::Object(obj))
}

fn ensure_regexp(vm: &mut Vm, value: &Value) -> Result<(Rc<crate::regex::Regex>, ObjRef), JsError> {
    if let Some(found) = regex_from_value(value) {
        return Ok(found);
    }
    let pattern = if matches!(value, Value::Undefined) {
        String::new()
    } else {
        vm.to_string(value)?
    };
    let created = make_regexp(vm, &pattern, "")?;
    Ok(regex_from_value(&created).unwrap())
}

fn expand_replacement(
    template: &str,
    matched: &str,
    groups: &[Option<String>],
    offset: usize,
    input: &str,
) -> String {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('$') => {
                chars.next();
                out.push('$');
            }
            Some('&') => {
                chars.next();
                out.push_str(matched);
            }
            Some('`') => {
                chars.next();
                out.push_str(&input[..offset.min(input.len())]);
            }
            Some('\'') => {
                chars.next();
                let end = (offset + matched.len()).min(input.len());
                out.push_str(&input[end..]);
            }
            Some(digit) if digit.is_ascii_digit() => {
                chars.next();
                let index = digit.to_digit(10).unwrap_or(0) as usize;
                if index >= 1 && index <= groups.len() {
                    if let Some(group) = &groups[index - 1] {
                        out.push_str(group);
                    }
                } else {
                    out.push('$');
                    out.push(digit);
                }
            }
            _ => out.push('$'),
        }
    }
    out
}

fn regex_replace(
    vm: &mut Vm,
    text: &str,
    regex: &crate::regex::Regex,
    replacement: &Value,
    all: bool,
) -> Result<String, JsError> {
    let global = regex.global || all;
    let mut out = String::new();
    let mut last = 0usize;
    let mut search_from = 0usize;
    loop {
        let Some(found) = regex.find(text, search_from) else {
            break;
        };
        out.push_str(&text[last..found.start]);
        let matched = &text[found.start..found.end];
        let groups: Vec<Option<String>> = found
            .groups
            .iter()
            .skip(1)
            .map(|group| group.map(|(a, b)| text[a..b].to_string()))
            .collect();
        if replacement.is_callable() {
            let mut call_args = vec![Value::str(matched)];
            for group in &groups {
                call_args.push(match group {
                    Some(group) => Value::from_string(group.clone()),
                    None => Value::Undefined,
                });
            }
            call_args.push(Value::Number(found.start as f64));
            call_args.push(Value::from_string(text.to_string()));
            let result = vm.call_value(replacement, Value::Undefined, &call_args)?;
            out.push_str(&vm.to_string(&result)?);
        } else {
            let template = vm.to_string(replacement)?;
            out.push_str(&expand_replacement(
                &template,
                matched,
                &groups,
                found.start,
                text,
            ));
        }
        last = found.end;
        if !global {
            break;
        }
        if found.end == found.start {
            if found.end >= text.len() {
                break;
            }
            let next = text[found.end..].chars().next().unwrap();
            search_from = found.end + next.len_utf8();
        } else {
            search_from = found.end;
        }
    }
    out.push_str(&text[last.min(text.len())..]);
    Ok(out)
}

fn string_replace_impl(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    all: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    let search = arg(args, 0);
    let replacement = arg(args, 1);
    if let Some((regex, _)) = regex_from_value(&search) {
        let result = regex_replace(vm, &text, &regex, &replacement, all)?;
        return Ok(Value::from_string(result));
    }
    let needle = vm.to_string(&search)?;
    let mut out = String::new();
    if needle.is_empty() {
        if all {
            let mut cursor = 0usize;
            for c in text.chars() {
                let offset = cursor;
                out.push_str(&replacement_for(vm, &replacement, "", &[], offset, &text)?);
                out.push(c);
                cursor += c.len_utf8();
            }
            out.push_str(&replacement_for(vm, &replacement, "", &[], cursor, &text)?);
            return Ok(Value::from_string(out));
        }
        out.push_str(&replacement_for(vm, &replacement, "", &[], 0, &text)?);
        out.push_str(&text);
        return Ok(Value::from_string(out));
    }
    let mut last = 0usize;
    let mut search_from = 0usize;
    loop {
        let Some(offset) = text[search_from..].find(&needle).map(|index| search_from + index) else {
            break;
        };
        out.push_str(&text[last..offset]);
        out.push_str(&replacement_for(
            vm,
            &replacement,
            &needle,
            &[],
            offset,
            &text,
        )?);
        last = offset + needle.len();
        search_from = last;
        if !all {
            break;
        }
    }
    out.push_str(&text[last..]);
    Ok(Value::from_string(out))
}

fn replacement_for(
    vm: &mut Vm,
    replacement: &Value,
    matched: &str,
    groups: &[Option<String>],
    offset: usize,
    input: &str,
) -> Result<String, JsError> {
    if replacement.is_callable() {
        let mut call_args = vec![Value::str(matched)];
        for group in groups {
            call_args.push(match group {
                Some(group) => Value::from_string(group.clone()),
                None => Value::Undefined,
            });
        }
        call_args.push(Value::Number(offset as f64));
        call_args.push(Value::from_string(input.to_string()));
        let result = vm.call_value(replacement, Value::Undefined, &call_args)?;
        vm.to_string(&result)
    } else {
        let template = vm.to_string(replacement)?;
        Ok(expand_replacement(&template, matched, groups, offset, input))
    }
}

fn string_replace(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    string_replace_impl(vm, this, args, false)
}

fn string_replace_all(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    string_replace_impl(vm, this, args, true)
}

fn string_split(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    let limit = if args.len() > 1 && !matches!(arg(args, 1), Value::Undefined) {
        let value = vm.to_uint32(&args[1])?;
        value as usize
    } else {
        usize::MAX
    };
    let separator = arg(args, 0);
    if matches!(separator, Value::Undefined) {
        return Ok(vm.new_array(vec![Value::from_string(text)]));
    }
    let mut parts: Vec<Value> = Vec::new();
    if let Some((regex, _)) = regex_from_value(&separator) {
        let mut last = 0usize;
        let mut search_from = 0usize;
        while parts.len() < limit {
            let Some(found) = regex.find(&text, search_from) else {
                break;
            };
            if found.end == found.start && found.start == last {
                if search_from >= text.len() {
                    break;
                }
                let next = text[search_from..].chars().next().unwrap();
                search_from += next.len_utf8();
                continue;
            }
            parts.push(Value::from_string(text[last..found.start].to_string()));
            last = found.end;
            search_from = found.end;
        }
        if parts.len() < limit {
            parts.push(Value::from_string(text[last..].to_string()));
        }
        return Ok(vm.new_array(parts));
    }
    let separator_text = vm.to_string(&separator)?;
    if separator_text.is_empty() {
        for c in text.chars().take(limit) {
            parts.push(Value::from_string(c.to_string()));
        }
    } else {
        for piece in text.split(&separator_text).take(limit) {
            parts.push(Value::from_string(piece.to_string()));
        }
    }
    Ok(vm.new_array(parts))
}

fn string_match(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    let (regex, _) = ensure_regexp(vm, &arg(args, 0))?;
    if regex.global {
        let mut results = Vec::new();
        let mut search_from = 0usize;
        loop {
            let Some(found) = regex.find(&text, search_from) else {
                break;
            };
            results.push(Value::from_string(text[found.start..found.end].to_string()));
            if found.end == found.start {
                if found.end >= text.len() {
                    break;
                }
                let next = text[found.end..].chars().next().unwrap();
                search_from = found.end + next.len_utf8();
            } else {
                search_from = found.end;
            }
        }
        if results.is_empty() {
            return Ok(Value::Null);
        }
        return Ok(vm.new_array(results));
    }
    match regex.find(&text, 0) {
        Some(found) => Ok(match_result_array(vm, &text, &found)),
        None => Ok(Value::Null),
    }
}

fn match_result_array(
    vm: &mut Vm,
    text: &str,
    found: &crate::regex::Match,
) -> Value {
    let mut items = Vec::with_capacity(found.groups.len());
    for group in &found.groups {
        items.push(match group {
            Some((start, end)) => Value::from_string(text[*start..*end].to_string()),
            None => Value::Undefined,
        });
    }
    let array = vm.new_array(items);
    if let Value::Object(obj) = &array {
        let mut borrowed = obj.borrow_mut();
        borrowed.define_data("index", Value::Number(found.start as f64));
        borrowed.define_data("input", Value::from_string(text.to_string()));
    }
    array
}

fn string_search(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    let (regex, _) = ensure_regexp(vm, &arg(args, 0))?;
    match regex.find(&text, 0) {
        Some(found) => Ok(Value::Number(found.start as f64)),
        None => Ok(Value::Number(-1.0)),
    }
}

fn string_to_string(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = this_string(vm, this)?;
    Ok(Value::from_string(text))
}

fn string_locale_compare(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let a = this_string(vm, this)?;
    let b = vm.to_string(&arg(args, 0))?;
    let result = match a.cmp(&b) {
        core::cmp::Ordering::Less => -1.0,
        core::cmp::Ordering::Equal => 0.0,
        core::cmp::Ordering::Greater => 1.0,
    };
    Ok(Value::Number(result))
}

fn install_string(vm: &mut Vm) {
    let proto = vm.builtins.string_proto.clone();
    let ctor = constructor(vm, &proto, "String", 1, string_ctor);
    {
        let mut borrowed = ctor.borrow_mut();
        borrowed.define_method(
            "fromCharCode",
            Value::Object(native_object(vm, "fromCharCode", 1, string_from_char_code)),
        );
        borrowed.define_method(
            "fromCodePoint",
            Value::Object(native_object(vm, "fromCodePoint", 1, string_from_code_point)),
        );
    }
    define_global(vm, "String", Value::Object(ctor));
    for (name, arity, f) in [
        ("charAt", 1u32, string_char_at as NativeFn),
        ("charCodeAt", 1, string_char_code_at),
        ("codePointAt", 1, string_char_code_at),
        ("at", 1, string_at),
        ("indexOf", 1, string_index_of),
        ("lastIndexOf", 1, string_last_index_of),
        ("includes", 1, string_includes),
        ("startsWith", 1, string_starts_with),
        ("endsWith", 1, string_ends_with),
        ("slice", 2, string_slice),
        ("substring", 2, string_substring),
        ("substr", 2, string_substr),
        ("toUpperCase", 0, string_to_upper),
        ("toLowerCase", 0, string_to_lower),
        ("trim", 0, string_trim),
        ("trimStart", 0, string_trim_start),
        ("trimEnd", 0, string_trim_end),
        ("concat", 1, string_concat),
        ("repeat", 1, string_repeat),
        ("padStart", 1, string_pad_start),
        ("padEnd", 1, string_pad_end),
        ("replace", 2, string_replace),
        ("replaceAll", 2, string_replace_all),
        ("split", 2, string_split),
        ("match", 1, string_match),
        ("search", 1, string_search),
        ("toString", 0, string_to_string),
        ("valueOf", 0, string_to_string),
        ("localeCompare", 1, string_locale_compare),
    ] {
        method(vm, &proto, name, arity, f);
    }
}

// -------------------------------------------------------------------- JSON

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
}

impl JsonParser {
    fn skip_ws(&mut self) {
        while let Some(c) = self.chars.get(self.pos) {
            if matches!(c, ' ' | '\t' | '\n' | '\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse_value(&mut self, vm: &mut Vm) -> Result<Value, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_object(vm),
            Some('[') => self.parse_array(vm),
            Some('"') => Ok(Value::from_string(self.parse_string()?)),
            Some('t') => {
                self.expect_word("true")?;
                Ok(Value::Bool(true))
            }
            Some('f') => {
                self.expect_word("false")?;
                Ok(Value::Bool(false))
            }
            Some('n') => {
                self.expect_word("null")?;
                Ok(Value::Null)
            }
            Some(c) if c == '-' || c.is_ascii_digit() => self.parse_number(),
            _ => Err("JSON 值无效".to_string()),
        }
    }

    fn expect_word(&mut self, word: &str) -> Result<(), String> {
        for expected in word.chars() {
            if self.bump() != Some(expected) {
                return Err(format!("JSON 期望 '{word}'"));
            }
        }
        Ok(())
    }

    fn parse_object(&mut self, vm: &mut Vm) -> Result<Value, String> {
        self.bump(); // {
        let object = vm.new_object();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Value::Object(object));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return Err("JSON 对象键必须是字符串".to_string());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump() != Some(':') {
                return Err("JSON 对象缺少 ':'".to_string());
            }
            let value = self.parse_value(vm)?;
            object.borrow_mut().define_data(&key, value);
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some('}') => break,
                _ => return Err("JSON 对象缺少 ',' 或 '}'".to_string()),
            }
        }
        Ok(Value::Object(object))
    }

    fn parse_array(&mut self, vm: &mut Vm) -> Result<Value, String> {
        self.bump(); // [
        let mut values = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(vm.new_array(values));
        }
        loop {
            let value = self.parse_value(vm)?;
            values.push(value);
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some(']') => break,
                _ => return Err("JSON 数组缺少 ',' 或 ']'".to_string()),
            }
        }
        Ok(vm.new_array(values))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.bump() != Some('"') {
            return Err("JSON 字符串缺少引号".to_string());
        }
        let mut out = String::new();
        loop {
            let c = self.bump().ok_or_else(|| "JSON 字符串未闭合".to_string())?;
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let escape = self.bump().ok_or_else(|| "JSON 转义未完成".to_string())?;
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let mut value = 0u32;
                            for _ in 0..4 {
                                let digit = self
                                    .bump()
                                    .and_then(|c| c.to_digit(16))
                                    .ok_or_else(|| "JSON \\u 转义无效".to_string())?;
                                value = value * 16 + digit;
                            }
                            if (0xd800..0xdc00).contains(&value)
                                && self.peek() == Some('\\')
                                && self.chars.get(self.pos + 1) == Some(&'u')
                            {
                                self.bump();
                                self.bump();
                                let mut low = 0u32;
                                for _ in 0..4 {
                                    let digit = self
                                        .bump()
                                        .and_then(|c| c.to_digit(16))
                                        .ok_or_else(|| "JSON \\u 转义无效".to_string())?;
                                    low = low * 16 + digit;
                                }
                                if (0xdc00..0xe000).contains(&low) {
                                    let combined = 0x10000 + ((value - 0xd800) << 10) + (low - 0xdc00);
                                    out.push(char::from_u32(combined).unwrap_or('\u{fffd}'));
                                    continue;
                                }
                            }
                            out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
                        }
                        _ => return Err("JSON 无效转义".to_string()),
                    }
                }
                other if (other as u32) < 0x20 => {
                    return Err("JSON 字符串中有未转义的控制字符".to_string());
                }
                other => out.push(other),
            }
        }
    }

    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        if self.peek() == Some('0') {
            self.bump();
        } else {
            let mut digits = 0;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
                digits += 1;
            }
            if digits == 0 {
                return Err("JSON 数字无效".to_string());
            }
        }
        if self.peek() == Some('.') {
            self.bump();
            let mut digits = 0;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
                digits += 1;
            }
            if digits == 0 {
                return Err("JSON 数字小数部分无效".to_string());
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            let mut digits = 0;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
                digits += 1;
            }
            if digits == 0 {
                return Err("JSON 数字指数部分无效".to_string());
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        text.parse::<f64>()
            .map(Value::Number)
            .map_err(|_| "JSON 数字无效".to_string())
    }
}

fn json_parse(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = vm.to_string(&arg(args, 0))?;
    let mut parser = JsonParser {
        chars: text.chars().collect(),
        pos: 0,
    };
    let value = parser
        .parse_value(vm)
        .map_err(|message| vm.syntax_error(&message))?;
    parser.skip_ws();
    if parser.pos < parser.chars.len() {
        return Err(vm.syntax_error("JSON 末尾有多余内容"));
    }
    let reviver = arg(args, 1);
    if reviver.is_callable() {
        let holder = vm.new_object();
        holder.borrow_mut().define_data("", value);
        return revive(vm, &Value::Object(holder), "", &reviver);
    }
    Ok(value)
}

fn revive(
    vm: &mut Vm,
    holder: &Value,
    key: &str,
    reviver: &Value,
) -> Result<Value, JsError> {
    let value = vm.get_property(holder, key)?;
    if let Value::Object(obj) = &value {
        let keys = vm.own_keys(obj, true);
        for child in keys {
            let revived = revive(vm, &value, &child, reviver)?;
            if matches!(revived, Value::Undefined) {
                vm.set_property(&value, &child, Value::Undefined)?;
                let mut borrowed = obj.borrow_mut();
                borrowed.remove(&child);
            } else {
                vm.set_property(&value, &child, revived)?;
            }
        }
    }
    vm.call_value(
        reviver,
        holder.clone(),
        &[Value::from_string(key.to_string()), value],
    )
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_stringify_value(
    vm: &mut Vm,
    value: &Value,
    space: &str,
    depth: usize,
    visited: &mut Vec<usize>,
) -> Result<Option<String>, JsError> {
    let mut value = value.clone();
    if let Value::Object(_) = &value {
        let to_json = vm.get_property(&value, "toJSON")?;
        if to_json.is_callable() {
            value = vm.call_value(&to_json, value.clone(), &[Value::str("")])?;
        }
    }
    if let Value::Object(obj) = &value {
        let callable = {
            let borrowed = obj.borrow();
            borrowed.is_callable()
        };
        if callable {
            return Ok(None);
        }
    }
    match &value {
        Value::Undefined | Value::Hole => Ok(None),
        Value::Null => Ok(Some("null".to_string())),
        Value::Bool(true) => Ok(Some("true".to_string())),
        Value::Bool(false) => Ok(Some("false".to_string())),
        Value::Number(number) => {
            if number.is_finite() {
                Ok(Some(numfmt::number_to_string(*number)))
            } else {
                Ok(Some("null".to_string()))
            }
        }
        Value::Str(text) => Ok(Some(json_escape(text))),
        Value::Object(obj) => {
            let pointer = Rc::as_ptr(obj) as usize;
            if visited.contains(&pointer) {
                return Err(vm.type_error("JSON.stringify 遇到循环引用"));
            }
            visited.push(pointer);
            let result = (|| -> Result<Option<String>, JsError> {
                let kind_is_array = obj.borrow().is_array();
                let newline = if space.is_empty() { "" } else { "\n" };
                if kind_is_array {
                    let length = {
                        let borrowed = obj.borrow();
                        borrowed.elements().map(|values| values.len()).unwrap_or(0)
                    };
                    if length == 0 {
                        return Ok(Some("[]".to_string()));
                    }
                    let mut parts = Vec::with_capacity(length);
                    for index in 0..length {
                        let key = numfmt::number_to_string(index as f64);
                        let element = vm.get_property(&value, &key)?;
                        let rendered = json_stringify_value(vm, &element, space, depth + 1, visited)?;
                        parts.push(rendered.unwrap_or_else(|| "null".to_string()));
                    }
                    let indent = space.repeat(depth);
                    let inner_indent = space.repeat(depth + 1);
                    let body = parts.join(&format!(",{newline}{inner_indent}"));
                    if space.is_empty() {
                        return Ok(Some(format!("[{body}]")));
                    }
                    return Ok(Some(format!("[{newline}{inner_indent}{body}{newline}{indent}]")));
                }
                let keys = vm.own_keys(obj, true);
                let mut parts = Vec::new();
                for key in keys {
                    let child = vm.get_property(&value, &key)?;
                    if let Some(rendered) =
                        json_stringify_value(vm, &child, space, depth + 1, visited)?
                    {
                        let separator = if space.is_empty() { ":" } else { ": " };
                        parts.push(format!("{}{separator}{rendered}", json_escape(&key)));
                    }
                }
                if parts.is_empty() {
                    return Ok(Some("{}".to_string()));
                }
                let indent = space.repeat(depth);
                let inner_indent = space.repeat(depth + 1);
                let body = parts.join(&format!(",{newline}{inner_indent}"));
                if space.is_empty() {
                    return Ok(Some(format!("{{{body}}}")));
                }
                Ok(Some(format!("{{{newline}{inner_indent}{body}{newline}{indent}}}")))
            })();
            visited.pop();
            result
        }
    }
}

fn json_stringify(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    let space_value = arg(args, 2);
    let space = match space_value {
        Value::Number(number) => {
            let count = number.trunc().clamp(0.0, 10.0) as usize;
            " ".repeat(count)
        }
        Value::Str(text) => text.chars().take(10).collect(),
        _ => String::new(),
    };
    let mut visited = Vec::new();
    match json_stringify_value(vm, &value, &space, 0, &mut visited)? {
        Some(text) => Ok(Value::from_string(text)),
        None => Ok(Value::Undefined),
    }
}

fn install_json(vm: &mut Vm) {
    let json = vm.new_object();
    {
        let mut borrowed = json.borrow_mut();
        borrowed.define_method("parse", Value::Object(native_object(vm, "parse", 2, json_parse)));
        borrowed.define_method(
            "stringify",
            Value::Object(native_object(vm, "stringify", 3, json_stringify)),
        );
    }
    define_global(vm, "JSON", Value::Object(json));
}

// ------------------------------------------------------------------ Errors

fn error_construct(
    vm: &mut Vm,
    proto: &ObjRef,
    name: &str,
    args: &[Value],
) -> Result<Value, JsError> {
    let message = if args.is_empty() || matches!(arg(args, 0), Value::Undefined) {
        String::new()
    } else {
        vm.to_string(&args[0])?
    };
    let value = vm.make_error(proto.clone(), name, &message);
    Ok(value)
}

fn error_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let proto = vm.builtins.error_proto.clone();
    error_construct(vm, &proto, "Error", args)
}

fn type_error_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let proto = vm.builtins.type_error_proto.clone();
    error_construct(vm, &proto, "TypeError", args)
}

fn range_error_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let proto = vm.builtins.range_error_proto.clone();
    error_construct(vm, &proto, "RangeError", args)
}

fn reference_error_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let proto = vm.builtins.reference_error_proto.clone();
    error_construct(vm, &proto, "ReferenceError", args)
}

fn syntax_error_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let proto = vm.builtins.syntax_error_proto.clone();
    error_construct(vm, &proto, "SyntaxError", args)
}

fn error_to_string(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let name = vm.get_property(this, "name")?;
    let message = vm.get_property(this, "message")?;
    let name = if matches!(name, Value::Undefined) {
        "Error".to_string()
    } else {
        vm.to_string(&name)?
    };
    let message = if matches!(message, Value::Undefined) {
        String::new()
    } else {
        vm.to_string(&message)?
    };
    let text = if message.is_empty() {
        name
    } else if name.is_empty() {
        message
    } else {
        format!("{name}: {message}")
    };
    Ok(Value::from_string(text))
}

fn install_errors(vm: &mut Vm) {
    let error_proto = vm.builtins.error_proto.clone();
    method(vm, &error_proto, "toString", 0, error_to_string);
    let error_ctor_obj = constructor(vm, &error_proto, "Error", 1, error_ctor);
    define_global(vm, "Error", Value::Object(error_ctor_obj));
    for (name, proto, f) in [
        ("TypeError", vm.builtins.type_error_proto.clone(), type_error_ctor as NativeFn),
        ("RangeError", vm.builtins.range_error_proto.clone(), range_error_ctor),
        ("ReferenceError", vm.builtins.reference_error_proto.clone(), reference_error_ctor),
        ("SyntaxError", vm.builtins.syntax_error_proto.clone(), syntax_error_ctor),
    ] {
        let ctor = constructor(vm, &proto, name, 1, f);
        define_global(vm, name, Value::Object(ctor));
    }
}

// ------------------------------------------------------------------ Map/Set

fn make_map_value(vm: &Vm) -> Value {
    Value::Object(Rc::new(RefCell::new(Object {
        proto: Some(vm.builtins.map_proto.clone()),
        props: Vec::new(),
        kind: ObjKind::Map(Vec::new()),
        extensible: true,
    })))
}

fn make_set_value(vm: &Vm) -> Value {
    Value::Object(Rc::new(RefCell::new(Object {
        proto: Some(vm.builtins.set_proto.clone()),
        props: Vec::new(),
        kind: ObjKind::Set(Vec::new()),
        extensible: true,
    })))
}

fn map_ctor_native(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let map = make_map_value(vm);
    let iterable = arg(args, 0);
    if !iterable.is_nullish() {
        let items = vm.iterable_values(&iterable)?;
        for item in items {
            let pair = vm.iterable_values(&item)?;
            let key = pair.first().cloned().unwrap_or(Value::Undefined);
            let value = pair.get(1).cloned().unwrap_or(Value::Undefined);
            map_insert(&map, key, value);
        }
    }
    Ok(map)
}

fn map_insert(target: &Value, key: Value, value: Value) {
    if let Value::Object(obj) = target {
        let mut borrowed = obj.borrow_mut();
        if let ObjKind::Map(entries) = &mut borrowed.kind {
            if let Some(slot) = entries.iter_mut().find(|(existing, _)| existing.same_value_zero(&key)) {
                slot.1 = value;
            } else {
                entries.push((key, value));
            }
        }
    }
}

fn map_object(vm: &mut Vm, this: &Value) -> Result<ObjRef, JsError> {
    if let Value::Object(obj) = this {
        let is_map = {
            let borrowed = obj.borrow();
            matches!(borrowed.kind, ObjKind::Map(_))
        };
        if is_map {
            return Ok(obj.clone());
        }
    }
    Err(vm.type_error("需要 Map 对象"))
}

fn map_set_method(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let _ = map_object(vm, this)?;
    map_insert(this, arg(args, 0), arg(args, 1));
    Ok(this.clone())
}

fn map_get_method(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = map_object(vm, this)?;
    let key = arg(args, 0);
    let borrowed = obj.borrow();
    if let ObjKind::Map(entries) = &borrowed.kind {
        for (existing, value) in entries {
            if existing.same_value_zero(&key) {
                return Ok(value.clone());
            }
        }
    }
    Ok(Value::Undefined)
}

fn map_has_method(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = map_object(vm, this)?;
    let key = arg(args, 0);
    let borrowed = obj.borrow();
    let found = match &borrowed.kind {
        ObjKind::Map(entries) => entries.iter().any(|(existing, _)| existing.same_value_zero(&key)),
        _ => false,
    };
    Ok(Value::Bool(found))
}

fn map_delete_method(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = map_object(vm, this)?;
    let key = arg(args, 0);
    let mut borrowed = obj.borrow_mut();
    if let ObjKind::Map(entries) = &mut borrowed.kind {
        if let Some(position) = entries.iter().position(|(existing, _)| existing.same_value_zero(&key)) {
            entries.remove(position);
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn map_clear_method(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = map_object(vm, this)?;
    let mut borrowed = obj.borrow_mut();
    if let ObjKind::Map(entries) = &mut borrowed.kind {
        entries.clear();
    }
    Ok(Value::Undefined)
}

fn map_for_each(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = map_object(vm, this)?;
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Map.prototype.forEach 需要函数"));
    }
    let this_arg = arg(args, 1);
    let entries = {
        let borrowed = obj.borrow();
        match &borrowed.kind {
            ObjKind::Map(entries) => entries.clone(),
            _ => Vec::new(),
        }
    };
    for (key, value) in entries {
        vm.call_value(
            &callback,
            this_arg.clone(),
            &[value, key, this.clone()],
        )?;
    }
    Ok(Value::Undefined)
}

fn map_keys_method(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = map_object(vm, this)?;
    let values: Vec<Value> = {
        let borrowed = obj.borrow();
        match &borrowed.kind {
            ObjKind::Map(entries) => entries.iter().map(|(key, _)| key.clone()).collect(),
            _ => Vec::new(),
        }
    };
    Ok(vm.new_iterator(IteratorState::Indexed { values, index: 0 }))
}

fn map_values_method(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = map_object(vm, this)?;
    let values: Vec<Value> = {
        let borrowed = obj.borrow();
        match &borrowed.kind {
            ObjKind::Map(entries) => entries.iter().map(|(_, value)| value.clone()).collect(),
            _ => Vec::new(),
        }
    };
    Ok(vm.new_iterator(IteratorState::Indexed { values, index: 0 }))
}

fn map_entries_method(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = map_object(vm, this)?;
    let pairs = {
        let borrowed = obj.borrow();
        match &borrowed.kind {
            ObjKind::Map(entries) => entries.clone(),
            _ => Vec::new(),
        }
    };
    Ok(vm.new_iterator(IteratorState::Entries { pairs, index: 0 }))
}

fn set_ctor_native(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let set = make_set_value(vm);
    let iterable = arg(args, 0);
    if !iterable.is_nullish() {
        let items = vm.iterable_values(&iterable)?;
        for item in items {
            set_insert(&set, item);
        }
    }
    Ok(set)
}

fn set_insert(target: &Value, value: Value) {
    if let Value::Object(obj) = target {
        let mut borrowed = obj.borrow_mut();
        if let ObjKind::Set(values) = &mut borrowed.kind {
            if !values.iter().any(|existing| existing.same_value_zero(&value)) {
                values.push(value);
            }
        }
    }
}

fn set_object(vm: &mut Vm, this: &Value) -> Result<ObjRef, JsError> {
    if let Value::Object(obj) = this {
        let is_set = {
            let borrowed = obj.borrow();
            matches!(borrowed.kind, ObjKind::Set(_))
        };
        if is_set {
            return Ok(obj.clone());
        }
    }
    Err(vm.type_error("需要 Set 对象"))
}

fn set_add_method(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let _ = set_object(vm, this)?;
    set_insert(this, arg(args, 0));
    Ok(this.clone())
}

fn set_has_method(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = set_object(vm, this)?;
    let value = arg(args, 0);
    let borrowed = obj.borrow();
    let found = match &borrowed.kind {
        ObjKind::Set(values) => values.iter().any(|existing| existing.same_value_zero(&value)),
        _ => false,
    };
    Ok(Value::Bool(found))
}

fn set_delete_method(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = set_object(vm, this)?;
    let value = arg(args, 0);
    let mut borrowed = obj.borrow_mut();
    if let ObjKind::Set(values) = &mut borrowed.kind {
        if let Some(position) = values.iter().position(|existing| existing.same_value_zero(&value)) {
            values.remove(position);
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn set_clear_method(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = set_object(vm, this)?;
    let mut borrowed = obj.borrow_mut();
    if let ObjKind::Set(values) = &mut borrowed.kind {
        values.clear();
    }
    Ok(Value::Undefined)
}

fn set_for_each(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = set_object(vm, this)?;
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return Err(vm.type_error("Set.prototype.forEach 需要函数"));
    }
    let this_arg = arg(args, 1);
    let values = {
        let borrowed = obj.borrow();
        match &borrowed.kind {
            ObjKind::Set(values) => values.clone(),
            _ => Vec::new(),
        }
    };
    for value in values {
        vm.call_value(
            &callback,
            this_arg.clone(),
            &[value.clone(), value, this.clone()],
        )?;
    }
    Ok(Value::Undefined)
}

fn set_values_method(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = set_object(vm, this)?;
    let values = {
        let borrowed = obj.borrow();
        match &borrowed.kind {
            ObjKind::Set(values) => values.clone(),
            _ => Vec::new(),
        }
    };
    Ok(vm.new_iterator(IteratorState::Indexed { values, index: 0 }))
}

fn set_entries_method(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let obj = set_object(vm, this)?;
    let pairs = {
        let borrowed = obj.borrow();
        match &borrowed.kind {
            ObjKind::Set(values) => values
                .iter()
                .map(|value| (value.clone(), value.clone()))
                .collect(),
            _ => Vec::new(),
        }
    };
    Ok(vm.new_iterator(IteratorState::Entries { pairs, index: 0 }))
}

fn install_map_set(vm: &mut Vm) {
    let map_proto = vm.builtins.map_proto.clone();
    let map_ctor = constructor(vm, &map_proto, "Map", 0, map_ctor_native);
    for (name, arity, f) in [
        ("set", 2u32, map_set_method as NativeFn),
        ("get", 1, map_get_method),
        ("has", 1, map_has_method),
        ("delete", 1, map_delete_method),
        ("clear", 0, map_clear_method),
        ("forEach", 1, map_for_each),
        ("keys", 0, map_keys_method),
        ("values", 0, map_values_method),
        ("entries", 0, map_entries_method),
    ] {
        method(vm, &map_proto, name, arity, f);
    }
    define_global(vm, "Map", Value::Object(map_ctor));
    let set_proto = vm.builtins.set_proto.clone();
    let set_ctor = constructor(vm, &set_proto, "Set", 0, set_ctor_native);
    for (name, arity, f) in [
        ("add", 1u32, set_add_method as NativeFn),
        ("has", 1, set_has_method),
        ("delete", 1, set_delete_method),
        ("clear", 0, set_clear_method),
        ("forEach", 1, set_for_each),
        ("keys", 0, set_values_method),
        ("values", 0, set_values_method),
        ("entries", 0, set_entries_method),
    ] {
        method(vm, &set_proto, name, arity, f);
    }
    define_global(vm, "Set", Value::Object(set_ctor));
}

// -------------------------------------------------------------------- Date

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn make_date_ms(year: i64, month: i64, day: i64, hours: i64, minutes: i64, seconds: i64, millis: i64) -> f64 {
    // Normalise month overflow the way `Date.UTC` does.
    let year = year + (month - 1).div_euclid(12);
    let month = (month - 1).rem_euclid(12) + 1;
    let days = days_from_civil(year, month, day);
    days as f64 * 86_400_000.0
        + (hours as f64) * 3_600_000.0
        + (minutes as f64) * 60_000.0
        + (seconds as f64) * 1000.0
        + millis as f64
}

fn date_parts(ms: f64) -> (i64, u32, u32, u32, u32, u32, u32, u32) {
    if !ms.is_finite() {
        return (0, 0, 1, 0, 0, 0, 0, 0);
    }
    let days = (ms / 86_400_000.0).floor() as i64;
    let mut rest = ms - days as f64 * 86_400_000.0;
    if rest < 0.0 {
        rest += 86_400_000.0;
    }
    let (year, month, day) = civil_from_days(days);
    let weekday = (days + 4).rem_euclid(7) as u32;
    let hours = (rest / 3_600_000.0).floor() as u32;
    rest -= hours as f64 * 3_600_000.0;
    let minutes = (rest / 60_000.0).floor() as u32;
    rest -= minutes as f64 * 60_000.0;
    let seconds = (rest / 1000.0).floor() as u32;
    let millis = (rest - seconds as f64 * 1000.0).floor() as u32;
    (year, month - 1, day, weekday, hours, minutes, seconds, millis)
}

fn date_ctor_native(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let ms = if args.is_empty() {
        vm.now_millis()
    } else if args.len() == 1 {
        vm.to_number(&args[0])?
    } else {
        let mut values = [0.0f64; 7];
        values[2] = 1.0;
        for (index, value) in args.iter().take(7).enumerate() {
            values[index] = vm.to_number(value)?;
        }
        let year = if values[0] >= 0.0 && values[0] <= 99.0 {
            values[0] + 1900.0
        } else {
            values[0]
        };
        if values.iter().any(|value| !value.is_finite()) {
            f64::NAN
        } else {
            make_date_ms(
                year as i64,
                values[1] as i64 + 1,
                values[2] as i64,
                values[3] as i64,
                values[4] as i64,
                values[5] as i64,
                values[6] as i64,
            )
        }
    };
    let obj = Rc::new(RefCell::new(Object {
        proto: Some(vm.builtins.date_proto.clone()),
        props: Vec::new(),
        kind: ObjKind::Date(ms),
        extensible: true,
    }));
    Ok(Value::Object(obj))
}

fn date_now(
    vm: &mut Vm,
    _this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Number(vm.now_millis()))
}

fn date_utc(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut values = [0.0f64; 7];
    values[2] = 1.0;
    for (index, value) in args.iter().take(7).enumerate() {
        values[index] = vm.to_number(value)?;
    }
    let year = if values[0] >= 0.0 && values[0] <= 99.0 {
        values[0] + 1900.0
    } else {
        values[0]
    };
    if values.iter().any(|value| !value.is_finite()) {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(Value::Number(make_date_ms(
        year as i64,
        values[1] as i64 + 1,
        values[2] as i64,
        values[3] as i64,
        values[4] as i64,
        values[5] as i64,
        values[6] as i64,
    )))
}

fn this_date_ms(vm: &mut Vm, this: &Value) -> Result<f64, JsError> {
    if let Value::Object(obj) = this {
        let borrowed = obj.borrow();
        if let ObjKind::Date(ms) = borrowed.kind {
            return Ok(ms);
        }
    }
    Err(vm.type_error("需要 Date 对象"))
}

macro_rules! date_getter {
    ($name:ident, $index:expr) => {
        fn $name(
            vm: &mut Vm,
            this: &Value,
            _args: &[Value],
            _construct: bool,
        ) -> Result<Value, JsError> {
            let ms = this_date_ms(vm, this)?;
            if !ms.is_finite() {
                return Ok(Value::Number(f64::NAN));
            }
            let parts = date_parts(ms);
            let values = [
                parts.0 as f64,
                parts.1 as f64,
                parts.2 as f64,
                parts.3 as f64,
                parts.4 as f64,
                parts.5 as f64,
                parts.6 as f64,
                parts.7 as f64,
            ];
            Ok(Value::Number(values[$index]))
        }
    };
}

date_getter!(date_get_full_year, 0);
date_getter!(date_get_month, 1);
date_getter!(date_get_date, 2);
date_getter!(date_get_day, 3);
date_getter!(date_get_hours, 4);
date_getter!(date_get_minutes, 5);
date_getter!(date_get_seconds, 6);
date_getter!(date_get_milliseconds, 7);

fn date_get_time(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(Value::Number(this_date_ms(vm, this)?))
}

fn date_set_time(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let ms = vm.to_number(&arg(args, 0))?;
    if let Value::Object(obj) = this {
        let mut borrowed = obj.borrow_mut();
        if let ObjKind::Date(slot) = &mut borrowed.kind {
            *slot = ms;
            return Ok(Value::Number(ms));
        }
    }
    Err(vm.type_error("需要 Date 对象"))
}

fn date_to_iso_string(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let ms = this_date_ms(vm, this)?;
    if !ms.is_finite() {
        return Err(vm.range_error("无效的时间"));
    }
    let parts = date_parts(ms);
    let year = if parts.0 >= 0 && parts.0 <= 9999 {
        format!("{:04}", parts.0)
    } else {
        format!("{:+}", parts.0)
    };
    Ok(Value::from_string(format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year,
        parts.1 + 1,
        parts.2,
        parts.4,
        parts.5,
        parts.6,
        parts.7
    )))
}

fn date_to_string(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let ms = this_date_ms(vm, this)?;
    if !ms.is_finite() {
        return Ok(Value::str("Invalid Date"));
    }
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts = date_parts(ms);
    Ok(Value::from_string(format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000 (UTC)",
        WEEKDAYS[parts.3 as usize % 7],
        MONTHS[parts.1 as usize % 12],
        parts.2,
        parts.0,
        parts.4,
        parts.5,
        parts.6
    )))
}

fn date_to_json(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let ms = this_date_ms(vm, this)?;
    if !ms.is_finite() {
        return Ok(Value::Null);
    }
    date_to_iso_string(vm, this, &[], false)
}

fn install_date(vm: &mut Vm) {
    let proto = vm.builtins.date_proto.clone();
    let ctor = constructor(vm, &proto, "Date", 7, date_ctor_native);
    {
        let mut borrowed = ctor.borrow_mut();
        borrowed.define_method("now", Value::Object(native_object(vm, "now", 0, date_now)));
        borrowed.define_method("UTC", Value::Object(native_object(vm, "UTC", 7, date_utc)));
    }
    define_global(vm, "Date", Value::Object(ctor));
    for (name, arity, f) in [
        ("getTime", 0u32, date_get_time as NativeFn),
        ("valueOf", 0, date_get_time),
        ("getFullYear", 0, date_get_full_year),
        ("getUTCFullYear", 0, date_get_full_year),
        ("getMonth", 0, date_get_month),
        ("getUTCMonth", 0, date_get_month),
        ("getDate", 0, date_get_date),
        ("getUTCDate", 0, date_get_date),
        ("getDay", 0, date_get_day),
        ("getUTCDay", 0, date_get_day),
        ("getHours", 0, date_get_hours),
        ("getUTCHours", 0, date_get_hours),
        ("getMinutes", 0, date_get_minutes),
        ("getUTCMinutes", 0, date_get_minutes),
        ("getSeconds", 0, date_get_seconds),
        ("getUTCSeconds", 0, date_get_seconds),
        ("getMilliseconds", 0, date_get_milliseconds),
        ("getUTCMilliseconds", 0, date_get_milliseconds),
        ("setTime", 1, date_set_time),
        ("toISOString", 0, date_to_iso_string),
        ("toJSON", 0, date_to_json),
        ("toString", 0, date_to_string),
        ("toUTCString", 0, date_to_string),
    ] {
        method(vm, &proto, name, arity, f);
    }
}

// ------------------------------------------------------------------ RegExp

fn regexp_ctor_native(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let pattern_value = arg(args, 0);
    let flags_value = arg(args, 1);
    if let Some((regex, _)) = regex_from_value(&pattern_value) {
        let flags = if matches!(flags_value, Value::Undefined) {
            regex.flags.clone()
        } else {
            vm.to_string(&flags_value)?
        };
        return make_regexp(vm, &regex.source, &flags);
    }
    let pattern = if matches!(pattern_value, Value::Undefined) {
        String::new()
    } else {
        vm.to_string(&pattern_value)?
    };
    let flags = if matches!(flags_value, Value::Undefined) {
        String::new()
    } else {
        vm.to_string(&flags_value)?
    };
    make_regexp(vm, &pattern, &flags)
}

fn regexp_exec_native(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some((regex, _)) = regex_from_value(this) else {
        return Err(vm.type_error("RegExp.prototype.exec 需要正则对象"));
    };
    let text = vm.to_string(&arg(args, 0))?;
    let last_index_value = vm.get_property(this, "lastIndex")?;
    let last_index = vm.to_integer(&last_index_value)?.max(0.0) as usize;
    let start = if regex.global || regex.sticky {
        last_index.min(text.len())
    } else {
        0
    };
    match regex.find(&text, start) {
        Some(found) => {
            let array = match_result_array(vm, &text, &found);
            if regex.global || regex.sticky {
                vm.set_property(this, "lastIndex", Value::Number(found.end as f64))?;
            }
            Ok(array)
        }
        None => {
            if regex.global || regex.sticky {
                vm.set_property(this, "lastIndex", Value::Number(0.0))?;
            }
            Ok(Value::Null)
        }
    }
}

fn regexp_test_native(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    construct: bool,
) -> Result<Value, JsError> {
    let result = regexp_exec_native(vm, this, args, construct)?;
    Ok(Value::Bool(!matches!(result, Value::Null)))
}

fn regexp_to_string_native(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let Some((regex, _)) = regex_from_value(this) else {
        return Err(vm.type_error("RegExp.prototype.toString 需要正则对象"));
    };
    Ok(Value::from_string(format!(
        "/{}/{}",
        regex.source, regex.flags
    )))
}

fn install_regexp(vm: &mut Vm) {
    let proto = vm.builtins.regexp_proto.clone();
    let ctor = constructor(vm, &proto, "RegExp", 2, regexp_ctor_native);
    define_global(vm, "RegExp", Value::Object(ctor));
    method(vm, &proto, "exec", 1, regexp_exec_native);
    method(vm, &proto, "test", 1, regexp_test_native);
    method(vm, &proto, "toString", 0, regexp_to_string_native);
}

// ---------------------------------------------------------------- Iterator

fn iterator_next_native(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let next = vm.iterator_next(this);
    let result = vm.new_object();
    match next {
        Some(value) => {
            let mut borrowed = result.borrow_mut();
            borrowed.define_data("value", value);
            borrowed.define_data("done", Value::Bool(false));
        }
        None => {
            let mut borrowed = result.borrow_mut();
            borrowed.define_data("value", Value::Undefined);
            borrowed.define_data("done", Value::Bool(true));
        }
    }
    Ok(Value::Object(result))
}

fn install_iterator(vm: &mut Vm) {
    let proto = vm.builtins.iterator_proto.clone();
    method(vm, &proto, "next", 0, iterator_next_native);
    let generator = vm.builtins.generator_proto.clone();
    generator.borrow_mut().proto = Some(proto.clone());
    method(vm, &generator, "next", 1, generator_next_native);
    method(vm, &generator, "return", 1, generator_return_native);
    method(vm, &generator, "throw", 1, generator_throw_native);
    // Well-known `Symbol.iterator` returns the iterator itself or a fresh
    // array/map/set iterator.
    let key = vm.symbol_iterator.clone();
    if !key.is_empty() {
        let self_iter = Value::Object(native_object(vm, "[Symbol.iterator]", 0, iterator_self));
        proto.borrow_mut().define_method(&key, self_iter.clone());
        generator.borrow_mut().define_method(&key, self_iter);
        for builtin_proto in [
            vm.builtins.array_proto.clone(),
            vm.builtins.string_proto.clone(),
            vm.builtins.map_proto.clone(),
            vm.builtins.set_proto.clone(),
        ] {
            let iter = Value::Object(native_object(
                vm,
                "[Symbol.iterator]",
                0,
                collection_symbol_iterator,
            ));
            builtin_proto.borrow_mut().define_method(&key, iter);
        }
    }
}

fn iterator_self(
    _vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    Ok(this.clone())
}

fn collection_symbol_iterator(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    vm.make_iterator(this)
}

fn generator_next_native(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    vm.generator_step(this, 0, arg(args, 0))
}

fn generator_return_native(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    vm.generator_step(this, 1, arg(args, 0))
}

fn generator_throw_native(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    vm.generator_step(this, 2, arg(args, 0))
}

// ------------------------------------------------------------------ Symbol

static NEXT_SYMBOL_ID: AtomicU64 = AtomicU64::new(1);

fn make_symbol(vm: &Vm, description: String) -> Value {
    let id = NEXT_SYMBOL_ID.fetch_add(1, Ordering::Relaxed);
    Value::Object(Rc::new(RefCell::new(Object {
        proto: Some(vm.builtins.symbol_proto.clone()),
        props: Vec::new(),
        kind: ObjKind::Symbol(id, description),
        extensible: true,
    })))
}

fn symbol_call(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    construct: bool,
) -> Result<Value, JsError> {
    if construct {
        return Err(vm.type_error("Symbol 不能使用 new 调用"));
    }
    let description = match arg(args, 0) {
        Value::Undefined => String::new(),
        other => vm.to_string(&other)?,
    };
    Ok(make_symbol(vm, description))
}

fn symbol_description(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Value::Object(obj) = this {
        let description = {
            let borrowed = obj.borrow();
            match &borrowed.kind {
                ObjKind::Symbol(_, description) => Some(description.clone()),
                _ => None,
            }
        };
        if let Some(description) = description {
            return Ok(Value::from_string(description));
        }
    }
    let _ = vm;
    Ok(Value::Undefined)
}

fn symbol_to_string(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Value::Object(obj) = this {
        let description = {
            let borrowed = obj.borrow();
            match &borrowed.kind {
                ObjKind::Symbol(_, description) => Some(description.clone()),
                _ => None,
            }
        };
        if let Some(description) = description {
            return Ok(Value::from_string(format!("Symbol({description})")));
        }
    }
    Err(vm.type_error("Symbol.prototype.toString 需要 Symbol 接收者"))
}

fn symbol_value_of(
    vm: &mut Vm,
    this: &Value,
    _args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Value::Object(obj) = this {
        if matches!(obj.borrow().kind, ObjKind::Symbol(_, _)) {
            return Ok(this.clone());
        }
    }
    Err(vm.type_error("Symbol.prototype.valueOf 需要 Symbol 接收者"))
}

fn symbol_for(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let key = vm.to_string(&arg(args, 0))?;
    if let Value::Object(ctor) = this {
        let prop_key = format!("@@for:{key}");
        let existing = ctor.borrow().get_own(&prop_key).map(|prop| prop.value.clone());
        if let Some(symbol) = existing {
            return Ok(symbol);
        }
        let symbol = make_symbol(vm, key);
        ctor.borrow_mut().define_method(&prop_key, symbol.clone());
        return Ok(symbol);
    }
    Ok(Value::Undefined)
}

fn symbol_key_for(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let id = match &target {
        Value::Object(obj) => match &obj.borrow().kind {
            ObjKind::Symbol(id, _) => Some(*id),
            _ => None,
        },
        _ => None,
    };
    let Some(id) = id else {
        return Err(vm.type_error("Symbol.keyFor 需要 Symbol 参数"));
    };
    if let Value::Object(ctor) = this {
        let borrowed = ctor.borrow();
        for prop in &borrowed.props {
            if let Some(key) = prop.key.strip_prefix("@@for:") {
                if let Value::Object(symbol) = &prop.value {
                    if let ObjKind::Symbol(symbol_id, _) = &symbol.borrow().kind {
                        if *symbol_id == id {
                            return Ok(Value::from_string(key.to_string()));
                        }
                    }
                }
            }
        }
    }
    Ok(Value::Undefined)
}

fn install_symbol(vm: &mut Vm) {
    let proto = vm.builtins.symbol_proto.clone();
    method(vm, &proto, "toString", 0, symbol_to_string);
    method(vm, &proto, "valueOf", 0, symbol_value_of);
    {
        let getter = Value::Object(native_object(vm, "get description", 0, symbol_description));
        proto.borrow_mut().define(Prop {
            key: "description".to_string(),
            value: Value::Undefined,
            get: Some(getter),
            set: None,
            writable: false,
            enumerable: false,
            configurable: true,
        });
    }
    let ctor = constructor(vm, &proto, "Symbol", 1, symbol_call);
    method(vm, &ctor, "for", 1, symbol_for);
    method(vm, &ctor, "keyFor", 1, symbol_key_for);
    let iterator = make_symbol(vm, "Symbol.iterator".to_string());
    let async_iterator = make_symbol(vm, "Symbol.asyncIterator".to_string());
    let to_string_tag = make_symbol(vm, "Symbol.toStringTag".to_string());
    let has_instance = make_symbol(vm, "Symbol.hasInstance".to_string());
    for (name, symbol) in [
        ("iterator", iterator),
        ("asyncIterator", async_iterator),
        ("toStringTag", to_string_tag),
        ("hasInstance", has_instance),
    ] {
        ctor.borrow_mut().define(Prop {
            key: name.to_string(),
            value: symbol.clone(),
            get: None,
            set: None,
            writable: false,
            enumerable: false,
            configurable: false,
        });
        if name == "iterator" {
            if let Value::Object(obj) = &symbol {
                if let ObjKind::Symbol(id, _) = &obj.borrow().kind {
                    vm.symbol_iterator = format!("@@sym#{id}");
                }
            }
        }
    }
    define_global(vm, "Symbol", Value::Object(ctor));
}

// ----------------------------------------------------------------- Promise

fn bound_native_value(
    vm: &Vm,
    name: &str,
    arity: u32,
    function: NativeFn,
    bound: &Value,
) -> Value {
    let obj = native_object(vm, name, arity, function);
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

fn promise_receiver(vm: &mut Vm, this: &Value) -> Result<ObjRef, JsError> {
    match this {
        Value::Object(obj) if matches!(obj.borrow().kind, ObjKind::Promise(_)) => Ok(obj.clone()),
        _ => Err(vm.type_error("需要 Promise 接收者")),
    }
}

fn promise_ctor(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let executor = arg(args, 0);
    if !executor.is_callable() {
        return Err(vm.type_error("Promise 构造器需要一个执行函数"));
    }
    let promise = vm.new_promise();
    let (resolve, reject) = vm.promise_capability(&promise);
    if let Err(error) = vm.call_value(&executor, Value::Undefined, &[resolve, reject]) {
        vm.reject_promise(&promise, error.value);
    }
    Ok(Value::Object(promise))
}

fn promise_then(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let promise = promise_receiver(vm, this)?;
    let on_fulfilled = args.first().cloned().filter(|value| value.is_callable());
    let on_rejected = args.get(1).cloned().filter(|value| value.is_callable());
    let result = vm.new_promise();
    vm.add_reaction(&promise, on_fulfilled, on_rejected, result.clone());
    Ok(Value::Object(result))
}

fn promise_catch(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let promise = promise_receiver(vm, this)?;
    let on_rejected = args.first().cloned().filter(|value| value.is_callable());
    let result = vm.new_promise();
    vm.add_reaction(&promise, None, on_rejected, result.clone());
    Ok(Value::Object(result))
}

fn promise_finally(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let promise = promise_receiver(vm, this)?;
    let callback = arg(args, 0);
    let result = vm.new_promise();
    vm.add_finalizer(&promise, callback, result.clone());
    Ok(Value::Object(result))
}

fn promise_resolve_static(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    if let Value::Object(obj) = &value {
        if matches!(obj.borrow().kind, ObjKind::Promise(_)) {
            return Ok(value);
        }
    }
    let promise = vm.new_promise();
    vm.resolve_promise(&promise, value)?;
    Ok(Value::Object(promise))
}

fn promise_reject_static(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let promise = vm.new_promise();
    vm.reject_promise(&promise, arg(args, 0));
    Ok(Value::Object(promise))
}

fn promise_all_fulfill(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    if let Value::Object(wrapper) = this {
        let (state, index) = {
            let borrowed = wrapper.borrow();
            (
                borrowed
                    .get_own("__state__")
                    .and_then(|prop| prop.value.as_object()),
                borrowed.get_own("__index__").map(|prop| prop.value.clone()),
            )
        };
        if let (Some(state), Some(Value::Number(index))) = (state, index) {
            let results = state
                .borrow()
                .get_own("__results__")
                .and_then(|prop| prop.value.as_object());
            if let Some(results) = results {
                if let Some(values) = results.borrow_mut().elements_mut() {
                    let slot = index as usize;
                    if slot < values.len() {
                        values[slot] = value;
                    }
                }
            }
            let remaining = {
                let mut borrowed = state.borrow_mut();
                if let Some(prop) = borrowed.get_own_mut("__remaining__") {
                    let next = match prop.value {
                        Value::Number(number) => number - 1.0,
                        _ => 0.0,
                    };
                    prop.value = Value::Number(next);
                    next
                } else {
                    0.0
                }
            };
            if remaining <= 0.0 {
                let promise = state
                    .borrow()
                    .get_own("__promise__")
                    .and_then(|prop| prop.value.as_object());
                let array = state
                    .borrow()
                    .get_own("__results__")
                    .map(|prop| prop.value.clone());
                if let (Some(promise), Some(array)) = (promise, array) {
                    vm.resolve_promise(&promise, array)?;
                }
            }
        }
    }
    Ok(Value::Undefined)
}

fn promise_all_reject(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    if let Value::Object(state) = this {
        let promise = state
            .borrow()
            .get_own("__promise__")
            .and_then(|prop| prop.value.as_object());
        if let Some(promise) = promise {
            vm.reject_promise(&promise, arg(args, 0));
        }
    }
    Ok(Value::Undefined)
}

fn promise_all(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let values = arg_list(vm, args, 0)?;
    let result = vm.new_promise();
    if values.is_empty() {
        let empty = vm.new_array(Vec::new());
        vm.resolve_promise(&result, empty)?;
        return Ok(Value::Object(result));
    }
    let results = vm.new_array(vec![Value::Undefined; values.len()]);
    let state = vm.new_object();
    {
        let mut borrowed = state.borrow_mut();
        borrowed.define_data("__remaining__", Value::Number(values.len() as f64));
        borrowed.define_data("__results__", results);
        borrowed.define_data("__promise__", Value::Object(result.clone()));
    }
    for (index, item) in values.into_iter().enumerate() {
        let wrapper = vm.new_object();
        {
            let mut borrowed = wrapper.borrow_mut();
            borrowed.define_data("__state__", Value::Object(state.clone()));
            borrowed.define_data("__index__", Value::Number(index as f64));
        }
        let wrapper_value = Value::Object(wrapper);
        let fulfill = bound_native_value(vm, "fulfill", 1, promise_all_fulfill, &wrapper_value);
        let reject = bound_native_value(
            vm,
            "reject",
            1,
            promise_all_reject,
            &Value::Object(state.clone()),
        );
        let item_promise = if let Value::Object(obj) = &item {
            if matches!(obj.borrow().kind, ObjKind::Promise(_)) {
                obj.clone()
            } else {
                let promise = vm.new_promise();
                vm.resolve_promise(&promise, item)?;
                promise
            }
        } else {
            let promise = vm.new_promise();
            vm.resolve_promise(&promise, item)?;
            promise
        };
        let chained = vm.new_promise();
        vm.add_reaction(&item_promise, Some(fulfill), Some(reject), chained);
    }
    Ok(Value::Object(result))
}

fn promise_race(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let values = arg_list(vm, args, 0)?;
    let result = vm.new_promise();
    let (resolve, reject) = vm.promise_capability(&result);
    for item in values {
        let item_promise = if let Value::Object(obj) = &item {
            if matches!(obj.borrow().kind, ObjKind::Promise(_)) {
                obj.clone()
            } else {
                let promise = vm.new_promise();
                vm.resolve_promise(&promise, item)?;
                promise
            }
        } else {
            let promise = vm.new_promise();
            vm.resolve_promise(&promise, item)?;
            promise
        };
        let chained = vm.new_promise();
        vm.add_reaction(
            &item_promise,
            Some(resolve.clone()),
            Some(reject.clone()),
            chained,
        );
    }
    Ok(Value::Object(result))
}

fn install_promise(vm: &mut Vm) {
    let proto = vm.builtins.promise_proto.clone();
    method(vm, &proto, "then", 2, promise_then);
    method(vm, &proto, "catch", 1, promise_catch);
    method(vm, &proto, "finally", 1, promise_finally);
    let ctor = constructor(vm, &proto, "Promise", 1, promise_ctor);
    method(vm, &ctor, "resolve", 1, promise_resolve_static);
    method(vm, &ctor, "reject", 1, promise_reject_static);
    method(vm, &ctor, "all", 1, promise_all);
    method(vm, &ctor, "race", 1, promise_race);
    define_global(vm, "Promise", Value::Object(ctor));
}

// ----------------------------------------------------------------- Console

fn display_value(vm: &mut Vm, value: &Value) -> Result<String, JsError> {
    match value {
        Value::Undefined | Value::Hole => Ok("undefined".to_string()),
        Value::Null => Ok("null".to_string()),
        Value::Bool(true) => Ok("true".to_string()),
        Value::Bool(false) => Ok("false".to_string()),
        Value::Number(number) => Ok(numfmt::number_to_string(*number)),
        Value::Str(text) => Ok(text.to_string()),
        Value::Object(obj) => {
            let kind = {
                let borrowed = obj.borrow();
                match &borrowed.kind {
                    ObjKind::Function(func) => {
                        let name = if func.name.is_empty() {
                            "anonymous"
                        } else {
                            &func.name
                        };
                        Some(Ok(format!("[Function: {name}]")))
                    }
                    ObjKind::Array(_) => Some(Err(())),
                    ObjKind::Error => Some(Ok("[Error]".to_string())),
                    ObjKind::Map(_) => Some(Ok("[Map]".to_string())),
                    ObjKind::Set(_) => Some(Ok("[Set]".to_string())),
                    ObjKind::Date(_) => Some(Ok("[Date]".to_string())),
                    ObjKind::RegExp(regex) => {
                        Some(Ok(format!("/{}/{}", regex.source, regex.flags)))
                    }
                    _ => None,
                }
            };
            match kind {
                Some(Ok(text)) => return Ok(text),
                Some(Err(())) => {
                    let values = vm.iterable_values(value)?;
                    let mut parts = Vec::new();
                    for value in values {
                        parts.push(display_value(vm, &value)?);
                    }
                    return Ok(format!("[{}]", parts.join(", ")));
                }
                None => {}
            }
            let keys = vm.own_keys(obj, true);
            let mut parts = Vec::new();
            for key in keys {
                let child = vm.get_property(value, &key)?;
                parts.push(format!("{key}: {}", display_value(vm, &child)?));
            }
            Ok(format!("{{{}}}", parts.join(", ")))
        }
    }
}

fn console_print(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let mut line = String::new();
    for (index, value) in args.iter().enumerate() {
        if index > 0 {
            line.push(' ');
        }
        line.push_str(&display_value(vm, value)?);
    }
    vm.output.push(line);
    Ok(Value::Undefined)
}

fn install_console(vm: &mut Vm) {
    let console = vm.new_object();
    for name in ["log", "info", "warn", "error", "debug"] {
        console.borrow_mut().define_method(
            name,
            Value::Object(native_object(vm, name, 1, console_print)),
        );
    }
    define_global(vm, "console", Value::Object(console));
}

// ----------------------------------------------------------------- Globals

fn global_parse_int(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    construct: bool,
) -> Result<Value, JsError> {
    number_parse_int(vm, this, args, construct)
}

fn global_parse_float(
    vm: &mut Vm,
    this: &Value,
    args: &[Value],
    construct: bool,
) -> Result<Value, JsError> {
    number_parse_float(vm, this, args, construct)
}

fn global_is_nan(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let number = vm.to_number(&arg(args, 0))?;
    Ok(Value::Bool(number.is_nan()))
}

fn global_is_finite(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let number = vm.to_number(&arg(args, 0))?;
    Ok(Value::Bool(number.is_finite()))
}

fn encode_component(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = vm.to_string(&arg(args, 0))?;
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
            out.push(c);
        } else {
            let mut buffer = [0u8; 4];
            for byte in c.encode_utf8(&mut buffer).as_bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    Ok(Value::from_string(out))
}

fn decode_component(
    vm: &mut Vm,
    _this: &Value,
    args: &[Value],
    _construct: bool,
) -> Result<Value, JsError> {
    let text = vm.to_string(&arg(args, 0))?;
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    Ok(Value::from_string(String::from_utf8_lossy(&out).into_owned()))
}

fn install_globals(vm: &mut Vm) {
    define_global(vm, "parseInt", Value::Object(native_object(vm, "parseInt", 2, global_parse_int)));
    define_global(vm, "parseFloat", Value::Object(native_object(vm, "parseFloat", 1, global_parse_float)));
    define_global(vm, "isNaN", Value::Object(native_object(vm, "isNaN", 1, global_is_nan)));
    define_global(vm, "isFinite", Value::Object(native_object(vm, "isFinite", 1, global_is_finite)));
    define_global(vm, "encodeURIComponent", Value::Object(native_object(vm, "encodeURIComponent", 1, encode_component)));
    define_global(vm, "decodeURIComponent", Value::Object(native_object(vm, "decodeURIComponent", 1, decode_component)));
    define_global(vm, "NaN", Value::Number(f64::NAN));
    define_global(vm, "Infinity", Value::Number(f64::INFINITY));
    define_global(vm, "undefined", Value::Undefined);
    let global_value = Value::Object(vm.global_obj.clone());
    define_global(vm, "globalThis", global_value.clone());
    define_global(vm, "self", global_value);
}
