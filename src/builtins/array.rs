//! `Array.prototype` メソッド群。

use std::borrow::Cow;
use std::rc::Rc;

use super::{arg, lookup_method, norm_index};
use crate::value::*;
use crate::vm::{MAX_ARRAY_LEN, Vm, to_number};

const ARRAY_METHODS: &[(&str, usize)] = &[
    ("push", 1),
    ("pop", 0),
    ("shift", 0),
    ("unshift", 1),
    ("slice", 2),
    ("splice", 2),
    ("join", 1),
    ("indexOf", 1),
    ("includes", 1),
    ("concat", 1),
    ("map", 1),
    ("filter", 1),
    ("forEach", 1),
    ("find", 1),
    ("flatMap", 1),
    ("some", 1),
    ("every", 1),
];

#[inline]
fn with_array_ref<T>(this: &Value, f: impl FnOnce(&[Value]) -> T) -> Option<T> {
    if let Value::Object(o) = this
        && let ObjKind::Array(items) = &o.borrow().kind
    {
        return Some(f(items));
    }
    None
}

#[inline]
fn with_array_mut<T>(this: &Value, f: impl FnOnce(&mut Vec<Value>) -> T) -> Option<T> {
    if let Value::Object(o) = this
        && let ObjKind::Array(items) = &mut o.borrow_mut().kind
    {
        return Some(f(items));
    }
    None
}

pub(super) fn array_method(name: &str) -> Option<Value> {
    lookup_method(ARRAY_METHODS, name, call_array_method)
}

pub(super) fn call_array_method(
    vm: &mut Vm,
    this: Value,
    name: &str,
    args: &[Value],
) -> Option<Result<Value, Value>> {
    Some(match name {
        "push" => {
            let cur_len = with_array_ref(&this, <[Value]>::len).unwrap_or(0);
            if let Err(e) = vm.check_array_len(cur_len.saturating_add(args.len())) {
                return Some(Err(e));
            }
            let len = with_array_mut(&this, |items| {
                items.extend_from_slice(args);
                items.len()
            })
            .unwrap_or(0);
            Ok(Value::Number(len as f64))
        }
        "pop" => Ok(with_array_mut(&this, |items| items.pop())
            .flatten()
            .unwrap_or(Value::Undefined)),
        "shift" => Ok(with_array_mut(&this, |items| {
            if items.is_empty() {
                None
            } else {
                Some(items.remove(0))
            }
        })
        .flatten()
        .unwrap_or(Value::Undefined)),
        "unshift" => {
            let cur_len = with_array_ref(&this, <[Value]>::len).unwrap_or(0);
            if let Err(e) = vm.check_array_len(cur_len.saturating_add(args.len())) {
                return Some(Err(e));
            }
            let len = with_array_mut(&this, |items| {
                items.splice(0..0, args.iter().cloned());
                items.len()
            })
            .unwrap_or(0);
            Ok(Value::Number(len as f64))
        }
        "slice" => {
            let out = with_array_ref(&this, |items| {
                let len = items.len() as i64;
                let start = norm_index(args.first(), 0, len);
                let end = norm_index(args.get(1), len, len);
                if start < end {
                    items[start as usize..end as usize].to_vec()
                } else {
                    Vec::new()
                }
            })
            .unwrap_or_default();
            Ok(vm.alloc_array(out))
        }
        "splice" => array_splice(vm, &this, args),
        "join" => {
            let sep = match args.first() {
                Some(Value::Undefined) | None => Cow::Borrowed(","),
                Some(Value::Str(s)) => Cow::Borrowed(&**s),
                Some(v) => Cow::Owned(vm.to_display_string(v)),
            };
            let root_ptr = match &this {
                Value::Object(o) => Rc::as_ptr(o) as usize,
                _ => 0,
            };
            let rc = crate::vm::with_str_buf_rc(|out| {
                with_array_ref(&this, |items| {
                    for (i, it) in items.iter().enumerate() {
                        if i > 0 {
                            out.push_str(&sep);
                        }
                        if !matches!(it, Value::Undefined | Value::Null | Value::Uninit) {
                            if root_ptr != 0 {
                                crate::vm::to_string_into_with_root(it, root_ptr, out);
                            } else {
                                crate::vm::to_string_into(it, out);
                            }
                        }
                    }
                });
            });
            Ok(Value::Str(rc))
        }
        "indexOf" => {
            let target = args.first().unwrap_or(&Value::Undefined);
            let idx = with_array_ref(&this, |items| {
                let start = array_from_index(args.get(1), items.len());
                if start >= items.len() {
                    None
                } else {
                    items[start..]
                        .iter()
                        .position(|v| crate::value::strict_eq(v, target))
                        .map(|rel| start + rel)
                }
            })
            .flatten();
            Ok(Value::Number(idx.map(|i| i as f64).unwrap_or(-1.0)))
        }
        "includes" => {
            let target = args.first().unwrap_or(&Value::Undefined);
            let found = with_array_ref(&this, |items| {
                let start = array_from_index(args.get(1), items.len());
                if start >= items.len() {
                    false
                } else {
                    items[start..].iter().any(|v| same_value_zero(v, target))
                }
            })
            .unwrap_or(false);
            Ok(Value::Bool(found))
        }
        "concat" => array_concat(vm, &this, args),
        "map" => {
            let len = with_array_ref(&this, <[Value]>::len).unwrap_or(0);
            let mut out = Vec::with_capacity(len);
            array_iter_cb(vm, &this, arg(args, 0), |_it, res| {
                out.push(res);
                std::ops::ControlFlow::<()>::Continue(())
            })
            .map(|_| vm.alloc_array(out))
        }
        "filter" => {
            let mut out = Vec::new();
            array_iter_cb(vm, &this, arg(args, 0), |it, keep| {
                if keep.to_bool() {
                    out.push(it);
                }
                std::ops::ControlFlow::<()>::Continue(())
            })
            .map(|_| vm.alloc_array(out))
        }
        "forEach" => array_iter_cb(vm, &this, arg(args, 0), |_it, _res| {
            std::ops::ControlFlow::<()>::Continue(())
        })
        .map(|_| Value::Undefined),
        "find" => array_iter_cb(vm, &this, arg(args, 0), |it, hit| {
            if hit.to_bool() {
                std::ops::ControlFlow::Break(it)
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
        .map(|found| found.unwrap_or(Value::Undefined)),
        "flatMap" => array_flat_map(vm, &this, args),
        "some" => array_iter_cb(vm, &this, arg(args, 0), |_it, hit| {
            if hit.to_bool() {
                std::ops::ControlFlow::Break(true)
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
        .map(|hit| Value::Bool(hit.unwrap_or(false))),
        "every" => array_iter_cb(vm, &this, arg(args, 0), |_it, hit| {
            if !hit.to_bool() {
                std::ops::ControlFlow::Break(false)
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
        .map(|ok| Value::Bool(ok.unwrap_or(true))),
        _ => return None,
    })
}

fn array_splice(vm: &mut Vm, this: &Value, args: &[Value]) -> Result<Value, Value> {
    if args.is_empty() {
        return Ok(vm.alloc_array(Vec::new()));
    }
    let cur_len = with_array_ref(this, <[Value]>::len).unwrap_or(0);
    let len = cur_len as i64;
    let start = norm_index(args.first(), 0, len).clamp(0, len) as usize;
    let avail = cur_len - start;
    let del_count = match args.get(1) {
        None => avail,
        Some(v) => {
            let n = to_number(v);
            if n.is_nan() || n <= 0.0 {
                0
            } else if n >= avail as f64 {
                avail
            } else {
                n.trunc() as usize
            }
        }
    };
    let insert_count = args.len().saturating_sub(2);
    vm.check_array_len((cur_len - del_count).saturating_add(insert_count))?;
    let removed = with_array_mut(this, |items| {
        let mut rest = items.split_off(start.min(items.len()));
        let removed: Vec<Value> = rest.drain(0..del_count.min(rest.len())).collect();
        items.extend(args.iter().skip(2).cloned());
        items.append(&mut rest);
        removed
    })
    .unwrap_or_default();
    Ok(vm.alloc_array(removed))
}

fn array_concat(vm: &mut Vm, this: &Value, args: &[Value]) -> Result<Value, Value> {
    let mut total = with_array_ref(this, <[Value]>::len).unwrap_or(0);
    for a in args {
        let add = if let Value::Object(o) = a
            && let ObjKind::Array(items) = &o.borrow().kind
        {
            items.len()
        } else {
            1
        };
        total = total.saturating_add(add);
        vm.check_array_len(total)?;
    }
    let mut out = Vec::with_capacity(total);
    with_array_ref(this, |items| out.extend_from_slice(items));
    for a in args {
        if let Value::Object(o) = a
            && let ObjKind::Array(items) = &o.borrow().kind
        {
            out.extend_from_slice(items);
            continue;
        }
        out.push(a.clone());
    }
    Ok(vm.alloc_array(out))
}

fn array_flat_map(vm: &mut Vm, this: &Value, args: &[Value]) -> Result<Value, Value> {
    let mut out = Vec::new();
    let mut overflow = false;
    match array_iter_cb(vm, this, arg(args, 0), |_it, r| {
        let add = if let Value::Object(o) = &r
            && let ObjKind::Array(sub) = &o.borrow().kind
        {
            sub.len()
        } else {
            1
        };
        if out.len().saturating_add(add) > MAX_ARRAY_LEN {
            overflow = true;
            return std::ops::ControlFlow::Break(());
        }
        if let Value::Object(o) = &r
            && let ObjKind::Array(sub) = &o.borrow().kind
        {
            out.extend_from_slice(sub);
            return std::ops::ControlFlow::Continue(());
        }
        out.push(r);
        std::ops::ControlFlow::Continue(())
    }) {
        Err(e) => Err(e),
        Ok(_) if overflow => Err(vm.range_error(format!(
            "Invalid array length: 上限 ({MAX_ARRAY_LEN}) を超えています"
        ))),
        Ok(_) => Ok(vm.alloc_array(out)),
    }
}

/// `Array.prototype.{indexOf, includes}` の第 2 引数 `fromIndex` を正規化する（T-14）。
fn array_from_index(arg: Option<&Value>, len: usize) -> usize {
    let Some(v) = arg else {
        return 0;
    };
    if matches!(v, Value::Undefined) {
        return 0;
    }
    let n = to_number(v);
    if n.is_nan() || (n.is_infinite() && n.is_sign_negative()) {
        return 0;
    }
    if n.is_infinite() {
        return len;
    }
    let t = n.trunc();
    if t >= len as f64 {
        len
    } else if t < 0.0 {
        let idx = (len as f64) + t;
        if idx <= 0.0 { 0 } else { idx as usize }
    } else {
        t as usize
    }
}

/// 配列を先頭から `len` 件走査し、配列全体を複製せずにコールバックを呼び出す共通ヘルパー。
fn array_iter_cb<B>(
    vm: &mut Vm,
    this: &Value,
    cb: Value,
    mut on_elem: impl FnMut(Value, Value) -> std::ops::ControlFlow<B>,
) -> Result<Option<B>, Value> {
    let len = with_array_ref(this, <[Value]>::len).unwrap_or(0);
    for i in 0..len {
        let Some(it) = with_array_ref(this, |items| items.get(i).cloned()).flatten() else {
            break;
        };
        let res = vm.call_value(
            cb.clone(),
            Value::Undefined,
            &[it.clone(), Value::Number(i as f64), this.clone()],
        )?;
        if let std::ops::ControlFlow::Break(b) = on_elem(it, res) {
            return Ok(Some(b));
        }
    }
    Ok(None)
}
