//! グローバルオブジェクト・基本組み込みコンストラクタ（console / Object / Math / Number / Date / Error 等）。

use std::cell::RefCell;
use std::rc::Rc;

use super::{arg, arg_ref, define_props_obj, native, set_props, value_as_cow_str};
use crate::value::*;
use crate::vm::{
    MAX_ARRAY_LEN, Vm, is_internal_prop_key, own_enumerable_keys, to_int32, to_number,
    to_string_into,
};

// =====================================================================
// console
// =====================================================================

pub(super) fn install_console(vm: &mut Vm) {
    let log = native("log", 0, |vm, _this, args| {
        let mut line = String::new();
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                line.push(' ');
            }
            to_string_into(a, &mut line);
        }
        (vm.on_log)(&line);
        Ok(Value::Undefined)
    });
    define_props_obj(
        vm,
        "console",
        [
            ("log", log.clone()),
            ("error", log.clone()),
            ("warn", log.clone()),
            ("info", log),
        ],
    );
}

// =====================================================================
// Object
// =====================================================================

pub(super) fn install_object(vm: &mut Vm) {
    let obj_ctor = Value::native_ctor(
        "Object",
        1,
        BuiltinCtorTag::Object,
        Rc::new(|vm, _this, args| {
            if let Some(v @ Value::Object(_)) = args.first() {
                Ok(v.clone())
            } else {
                Ok(vm.alloc_plain_object())
            }
        }),
    );
    set_props(
        &obj_ctor,
        [
            (
                "keys",
                native("keys", 1, |vm, _this, args| {
                    Ok(vm.alloc_array(own_enumerable_keys(arg_ref(args, 0))))
                }),
            ),
            (
                "values",
                native("values", 1, |vm, _this, args| {
                    Ok(vm.alloc_array(own_enumerable_values(arg_ref(args, 0))))
                }),
            ),
            (
                "entries",
                native("entries", 1, |vm, _this, args| {
                    let pairs = own_enumerable_entries(vm, arg_ref(args, 0));
                    Ok(vm.alloc_array(pairs))
                }),
            ),
            (
                "assign",
                native("assign", 2, |_vm, _this, args| {
                    let target = arg(args, 0);
                    let Value::Object(t) = &target else {
                        return Ok(target);
                    };
                    for src in &args[1.min(args.len())..] {
                        if let Value::Object(s) = src {
                            if Rc::ptr_eq(t, s) {
                                continue;
                            }
                            let entries: Vec<(Rc<str>, Value)> = s
                                .borrow()
                                .props
                                .iter()
                                .filter_map(|(k, slot)| match slot {
                                    PropSlot::Value(v) if !is_internal_prop_key(k) => {
                                        Some((k.clone(), v.clone()))
                                    }
                                    _ => None,
                                })
                                .collect();
                            let mut tb = t.borrow_mut();
                            for (k, v) in entries {
                                tb.props.set_value(k, v);
                            }
                        }
                    }
                    Ok(target)
                }),
            ),
        ],
    );
    vm.define_global("Object", obj_ctor);
}

fn own_enumerable_entries(vm: &Vm, v: &Value) -> Vec<Value> {
    match v {
        Value::Object(o) => {
            let b = o.borrow();
            match &b.kind {
                ObjKind::Array(items) => {
                    let mut buf = std::fmt::NumBuffer::new();
                    items
                        .iter()
                        .enumerate()
                        .map(|(i, val)| {
                            vm.alloc_array(vec![
                                Value::Str(Rc::from(i.format_into(&mut buf))),
                                val.clone(),
                            ])
                        })
                        .collect()
                }
                _ => b
                    .props
                    .iter()
                    .filter_map(|(k, s)| match s {
                        PropSlot::Value(val) if !is_internal_prop_key(k) => {
                            Some(vm.alloc_array(vec![Value::Str(k.clone()), val.clone()]))
                        }
                        _ => None,
                    })
                    .collect(),
            }
        }
        _ => Vec::new(),
    }
}

fn own_enumerable_values(v: &Value) -> Vec<Value> {
    match v {
        Value::Object(o) => {
            let b = o.borrow();
            match &b.kind {
                ObjKind::Array(items) => items.clone(),
                _ => b
                    .props
                    .iter()
                    .filter_map(|(k, s)| match s {
                        PropSlot::Value(v) if !is_internal_prop_key(k) => Some(v.clone()),
                        _ => None,
                    })
                    .collect(),
            }
        }
        _ => Vec::new(),
    }
}

// =====================================================================
// Math
// =====================================================================

fn math_minmax(args: &[Value], init: f64, better: fn(f64, f64) -> bool) -> Value {
    let mut acc = init;
    for a in args {
        let n = to_number(a);
        if n.is_nan() {
            return Value::Number(f64::NAN);
        }
        if better(n, acc) {
            acc = n;
        }
    }
    Value::Number(acc)
}

pub(super) fn install_math(vm: &mut Vm) {
    macro_rules! unary {
        ($name:literal, $f:expr) => {
            (
                $name,
                native($name, 1, |_vm, _this, args| {
                    Ok(Value::Number($f(to_number(arg_ref(args, 0)))))
                }),
            )
        };
    }
    define_props_obj(
        vm,
        "Math",
        [
            unary!("floor", f64::floor),
            unary!("ceil", f64::ceil),
            unary!("round", |n: f64| (n + 0.5).floor()),
            unary!("abs", f64::abs),
            (
                "min",
                native("min", 2, |_vm, _this, args| {
                    Ok(math_minmax(args, f64::INFINITY, |a, b| a < b))
                }),
            ),
            (
                "max",
                native("max", 2, |_vm, _this, args| {
                    Ok(math_minmax(args, f64::NEG_INFINITY, |a, b| a > b))
                }),
            ),
            (
                "pow",
                native("pow", 2, |_vm, _this, args| {
                    Ok(Value::Number(
                        to_number(arg_ref(args, 0)).powf(to_number(arg_ref(args, 1))),
                    ))
                }),
            ),
            (
                "random",
                native("random", 0, |vm, _this, _args| {
                    Ok(Value::Number(vm.next_random()))
                }),
            ),
            ("PI", Value::Number(std::f64::consts::PI)),
        ],
    );
}

// =====================================================================
// Number / parseInt / parseFloat / Array / Function / Error
// =====================================================================

pub(super) fn install_number(vm: &mut Vm) {
    let number = native("Number", 1, |_vm, _this, args| {
        Ok(Value::Number(to_number(arg_ref(args, 0))))
    });
    set_props(
        &number,
        [
            (
                "isFinite",
                native("isFinite", 1, |_vm, _this, args| {
                    Ok(Value::Bool(
                        matches!(arg_ref(args, 0), Value::Number(n) if n.is_finite()),
                    ))
                }),
            ),
            ("NaN", Value::Number(f64::NAN)),
            ("POSITIVE_INFINITY", Value::Number(f64::INFINITY)),
            ("NEGATIVE_INFINITY", Value::Number(f64::NEG_INFINITY)),
        ],
    );
    vm.define_global("Number", number);
    vm.define_global("NaN", Value::Number(f64::NAN));
    vm.define_global("Infinity", Value::Number(f64::INFINITY));
    vm.define_global("undefined", Value::Undefined);
    vm.define_global("globalThis", Value::new_plain_object());
}

pub(super) fn install_globals_misc(vm: &mut Vm) {
    vm.register_native(
        "parseInt",
        2,
        Rc::new(|_vm, _this, args| {
            let s = value_as_cow_str(arg_ref(args, 0));
            let t = s.trim_start();
            let (neg, t) = if let Some(r) = t.strip_prefix('-') {
                (true, r)
            } else if let Some(r) = t.strip_prefix('+') {
                (false, r)
            } else {
                (false, t)
            };
            let radix_raw = to_int32(arg_ref(args, 1));
            let (radix, t) = if radix_raw == 0 {
                if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                    (16u32, hex)
                } else {
                    (10u32, t)
                }
            } else if !(2..=36).contains(&radix_raw) {
                return Ok(Value::Number(f64::NAN));
            } else {
                let r = radix_raw as u32;
                let t = if r == 16 {
                    t.strip_prefix("0x")
                        .or_else(|| t.strip_prefix("0X"))
                        .unwrap_or(t)
                } else {
                    t
                };
                (r, t)
            };
            let mut acc = 0.0f64;
            let mut any = false;
            let base = radix as f64;
            for c in t.chars() {
                let Some(d) = c.to_digit(radix) else {
                    break;
                };
                any = true;
                acc = acc * base + d as f64;
            }
            if !any {
                return Ok(Value::Number(f64::NAN));
            }
            Ok(Value::Number(if neg { -acc } else { acc }))
        }),
    );
    vm.register_native(
        "parseFloat",
        1,
        Rc::new(|_vm, _this, args| {
            let s = value_as_cow_str(arg_ref(args, 0));
            let t = s.trim();
            let bytes = t.as_bytes();
            let mut end = 0usize;
            if matches!(bytes.first(), Some(b'-' | b'+')) {
                end += 1;
            }
            let mut seen_dot = false;
            let mut seen_digit = false;
            while let Some(&b) = bytes.get(end) {
                if b.is_ascii_digit() {
                    seen_digit = true;
                    end += 1;
                } else if !seen_dot && b == b'.' {
                    seen_dot = true;
                    end += 1;
                } else {
                    break;
                }
            }
            if !seen_digit {
                return Ok(Value::Number(f64::NAN));
            }
            Ok(Value::Number(t[..end].parse::<f64>().unwrap_or(f64::NAN)))
        }),
    );
    vm.register_native(
        "String",
        1,
        Rc::new(|vm, _this, args| Ok(Value::str(vm.to_display_string(arg_ref(args, 0))))),
    );
    vm.register_native(
        "Boolean",
        1,
        Rc::new(|_vm, _this, args| Ok(Value::Bool(arg_ref(args, 0).to_bool()))),
    );
    vm.register_native(
        "isNaN",
        1,
        Rc::new(|_vm, _this, args| Ok(Value::Bool(to_number(arg_ref(args, 0)).is_nan()))),
    );
    let array_global = Value::native_ctor(
        "Array",
        1,
        BuiltinCtorTag::Array,
        Rc::new(|vm, _this, args| {
            if args.len() == 1
                && let Value::Number(n) = args[0]
            {
                if !n.is_finite() || n < 0.0 || n.fract() != 0.0 || n > (u32::MAX as f64) {
                    return Err(vm.range_error("Invalid array length"));
                }
                let len = n as usize;
                if len > MAX_ARRAY_LEN {
                    return Err(vm.range_error(format!(
                        "Invalid array length: 上限 ({MAX_ARRAY_LEN}) を超えています"
                    )));
                }
                return Ok(vm.alloc_array(vec![Value::Undefined; len]));
            }
            Ok(vm.alloc_array(args.to_vec()))
        }),
    );
    let array_is_array = native("isArray", 1, |_vm, _this, args| {
        Ok(Value::Bool(
            matches!(arg_ref(args, 0), Value::Object(o) if matches!(o.borrow().kind, ObjKind::Array(_))),
        ))
    });
    set_props(&array_global, [("isArray", array_is_array)]);
    vm.define_global("Array", array_global);

    // `new Function(...args, body)`: 実行時に自前パーサでコンパイルする。
    let fn_ctor = Value::native_ctor(
        "Function",
        1,
        BuiltinCtorTag::Function,
        Rc::new(|vm, _this, args| {
            let mut strs: Vec<String> = args.iter().map(|v| vm.to_display_string(v)).collect();
            let body = strs.pop().unwrap_or_default();
            match crate::compiler::compile_dynamic_function(&strs, &body) {
                Ok(chunk) => {
                    let fo = Rc::new(FunctionObj {
                        name: Rc::from("anonymous"),
                        chunk,
                        upvalues: Rc::new(Vec::new()),
                        is_arrow: false,
                        is_async: false,
                    });
                    Ok(vm.alloc_obj(ObjData::new(ObjKind::Function(fo))))
                }
                Err(e) => Err(vm.syntax_error(e.to_string())),
            }
        }),
    );
    vm.define_global("Function", fn_ctor);
}

pub(super) fn install_errors(vm: &mut Vm) {
    for (name, tag) in [
        ("Error", BuiltinCtorTag::Error),
        ("TypeError", BuiltinCtorTag::TypeError),
        ("RangeError", BuiltinCtorTag::RangeError),
        ("SyntaxError", BuiltinCtorTag::SyntaxError),
        ("ReferenceError", BuiltinCtorTag::ReferenceError),
    ] {
        let ctor = Value::native_ctor(
            name,
            1,
            tag,
            Rc::new(move |vm, _this, args| {
                let msg = if args.is_empty() {
                    String::new()
                } else {
                    vm.to_display_string(&args[0])
                };
                Ok(vm.make_error(name, msg))
            }),
        );
        vm.define_global(name, ctor);
    }
}

// =====================================================================
// Date（現在時刻はホスト注入。VM 自体は決定的に保つ）
// =====================================================================

fn date_time_ms(this: &Value) -> f64 {
    if let Value::Object(o) = this
        && let Some(PropSlot::Value(Value::Number(n))) = o.borrow().props.get("%time")
    {
        return *n;
    }
    0.0
}

pub(super) fn install_date(vm: &mut Vm) {
    let proto: ObjRef = Rc::new(RefCell::new(ObjData::new(ObjKind::Plain)));
    let get_time = native("getTime", 0, |_vm, this, _args| {
        Ok(Value::Number(date_time_ms(&this)))
    });
    let to_locale_string = native("toLocaleString", 0, |_vm, this, _args| {
        Ok(Value::str(format_epoch_millis(date_time_ms(&this))))
    });
    set_props(
        &Value::Object(proto.clone()),
        [
            ("getTime", get_time),
            ("toLocaleString", to_locale_string.clone()),
            ("toString", to_locale_string),
        ],
    );

    let proto_for_ctor = proto.clone();
    let date_ctor = Value::native_ctor(
        "Date",
        0,
        BuiltinCtorTag::Date,
        Rc::new(move |vm, _this, args| {
            let t = if let Some(Value::Number(n)) = args.first() {
                *n
            } else if let Some(now) = &vm.now_fn {
                now()
            } else {
                0.0
            };
            let mut inst = ObjData {
                kind: ObjKind::Plain,
                props: PropMap::new(),
                proto: Some(proto_for_ctor.clone()),
            };
            inst.props.set_value(Rc::from("%time"), Value::Number(t));
            Ok(vm.alloc_obj(inst))
        }),
    );
    set_props(&date_ctor, [("prototype", Value::Object(proto))]);
    vm.define_global("Date", date_ctor);
}

/// エポックミリ秒を `YYYY-MM-DD HH:MM:SS` へ変換する（グレゴリオ暦・UTC、
/// うるう秒は無視）。Howard Hinnant の civil_from_days アルゴリズムを使用。
fn format_epoch_millis(ms: f64) -> String {
    let total_seconds = (ms / 1000.0).floor() as i64;
    let days = total_seconds.div_euclid(86400);
    let secs_of_day = total_seconds.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let hh = secs_of_day / 3600;
    let mm = (secs_of_day % 3600) / 60;
    let ss = secs_of_day % 60;
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}
