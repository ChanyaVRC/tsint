//! JS セマンティクス寄りの純粋変換・算術/比較/等価演算ヘルパー群（Vm 不要）。

use std::cell::RefCell;
use std::rc::Rc;

use crate::value::*;

/// 呼び出し可能（関数・ネイティブ関数）かどうか。
pub fn is_callable(v: &Value) -> bool {
    matches!(
        v,
        Value::Object(o) if matches!(o.borrow().kind, ObjKind::Function(_) | ObjKind::Native(_))
    )
}

pub fn array_values(v: &Value) -> Vec<Value> {
    if let Value::Object(o) = v
        && let ObjKind::Array(items) = &o.borrow().kind
    {
        return items.clone();
    }
    Vec::new()
}

/// コンパイル済み正規表現から `RegExp` インスタンスを作る。
pub fn new_regex_value(re: Rc<crate::regex::Regex>) -> Value {
    Value::Object(Rc::new(RefCell::new(ObjData::new(ObjKind::Regex(re)))))
}

#[inline]
pub fn to_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => *n,
        Value::Undefined | Value::Uninit => f64::NAN,
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Str(s) => parse_js_number_str(s),
        Value::Object(_) => to_number_from_primitive(&to_primitive(v)),
    }
}

fn parse_radix_digits_f64(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let mut acc = 0.0f64;
    let base = radix as f64;
    for b in digits.bytes() {
        let d = match b {
            b'0'..=b'9' => (b - b'0') as u32,
            b'a'..=b'z' => (b - b'a' + 10) as u32,
            b'A'..=b'Z' => (b - b'A' + 10) as u32,
            _ => return f64::NAN,
        };
        if d >= radix {
            return f64::NAN;
        }
        acc = acc * base + d as f64;
    }
    acc
}

fn parse_js_number_str(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        0.0
    } else if t == "Infinity" || t == "+Infinity" {
        f64::INFINITY
    } else if t == "-Infinity" {
        f64::NEG_INFINITY
    } else if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        parse_radix_digits_f64(hex, 16)
    } else if let Some(bin) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        parse_radix_digits_f64(bin, 2)
    } else if let Some(oct) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        parse_radix_digits_f64(oct, 8)
    } else if t
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-' | b'e' | b'E'))
    {
        t.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

fn to_number_from_primitive(v: &Value) -> f64 {
    match v {
        Value::Object(_) => f64::NAN,
        other => to_number(other),
    }
}

#[inline]
pub fn to_int32(v: &Value) -> i32 {
    let n = to_number(v);
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let u = n.trunc().rem_euclid(4_294_967_296.0) as u32;
    u as i32
}

#[inline]
pub fn to_uint32(v: &Value) -> u32 {
    let n = to_number(v);
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(4_294_967_296.0) as u32
}

pub fn to_primitive(v: &Value) -> Value {
    match v {
        Value::Object(_) => Value::str(to_string_basic(v)),
        other => other.clone(),
    }
}

/// 整数フォーマット高速パスを使う `f64` の絶対値上限（`i64` キャストで精度欠落しない範囲）。
const FAST_INT_FORMAT_LIMIT: f64 = 1e15;
/// スレッドローカル文字列スクラッチの上限容量（これを超えたら縮める）。
const MAX_STR_SCRATCH_CAP: usize = 64 * 1024;

thread_local! {
    static STR_SCRATCH: RefCell<String> = const { RefCell::new(String::new()) };
}

/// 再利用可能なスレッドローカル `String` バッファへ書き込み、単一アロケーションで `Rc<str>` を生成する。
#[inline]
pub(crate) fn with_str_buf_rc(f: impl FnOnce(&mut String)) -> Rc<str> {
    STR_SCRATCH.with(|cell| {
        if let Ok(mut buf) = cell.try_borrow_mut() {
            buf.clear();
            f(&mut buf);
            let out = Rc::from(buf.as_str());
            if buf.capacity() > MAX_STR_SCRATCH_CAP {
                buf.clear();
                buf.shrink_to(MAX_STR_SCRATCH_CAP);
            }
            out
        } else {
            let mut local = String::new();
            f(&mut local);
            Rc::from(local.as_str())
        }
    })
}

/// `f64` が `i64` へ精度欠落なく整数変換できる場合のみスタックバッファへ文字列化する。
#[inline]
pub(crate) fn try_format_fast_int(n: f64, buf: &mut std::fmt::NumBuffer<i64>) -> Option<&str> {
    if n == 0.0 {
        return Some("0");
    }
    if n.abs() < FAST_INT_FORMAT_LIMIT {
        let i = n as i64;
        if (i as f64) == n {
            return Some(i.format_into(buf));
        }
    }
    None
}

pub(crate) fn number_to_js_string_into(n: f64, out: &mut String) {
    use std::fmt::Write;
    let mut buf = std::fmt::NumBuffer::new();
    if let Some(s) = try_format_fast_int(n, &mut buf) {
        out.push_str(s);
        return;
    }
    if n.is_nan() {
        out.push_str("NaN");
        return;
    }
    if n.is_infinite() {
        if n > 0.0 {
            out.push_str("Infinity");
        } else {
            out.push_str("-Infinity");
        }
        return;
    }
    let start = out.len();
    let _ = write!(out, "{n}");
    let slice = &out[start..];
    if slice.contains('e') {
        return;
    }
    if !slice.contains('.') {
        out.push_str(".0");
    }
    let trimmed_len = out[start..]
        .trim_end_matches('0')
        .trim_end_matches('.')
        .len();
    out.truncate(start + trimmed_len);
}

pub fn number_to_js_string(n: f64) -> String {
    let mut buf = std::fmt::NumBuffer::new();
    if let Some(s) = try_format_fast_int(n, &mut buf) {
        return s.to_owned();
    }
    let mut s = String::new();
    number_to_js_string_into(n, &mut s);
    s
}

const MAX_TO_STRING_DEPTH: usize = 256;

pub(crate) fn to_string_into(v: &Value, out: &mut String) {
    match v {
        Value::Str(s) => out.push_str(s),
        Value::Number(n) => number_to_js_string_into(*n, out),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Undefined | Value::Uninit => out.push_str("undefined"),
        Value::Null => out.push_str("null"),
        Value::Object(_) => {
            let mut visited = Vec::new();
            to_string_into_inner(v, out, &mut visited, 0);
        }
    }
}

/// ルートオブジェクト（例: `Array.prototype.join` のレシーバ配列）を訪問済みとして
/// 事前登録したうえで `to_string_into` を実行する（T-6）。
pub(crate) fn to_string_into_with_root(v: &Value, root_ptr: usize, out: &mut String) {
    match v {
        Value::Str(s) => out.push_str(s),
        Value::Number(n) => number_to_js_string_into(*n, out),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Undefined | Value::Uninit => out.push_str("undefined"),
        Value::Null => out.push_str("null"),
        Value::Object(_) => {
            let mut visited = vec![root_ptr];
            to_string_into_inner(v, out, &mut visited, 1);
        }
    }
}

fn to_string_into_inner(v: &Value, out: &mut String, visited: &mut Vec<usize>, depth: usize) {
    use std::fmt::Write;
    match v {
        Value::Str(s) => out.push_str(s),
        Value::Number(n) => number_to_js_string_into(*n, out),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Undefined | Value::Uninit => out.push_str("undefined"),
        Value::Null => out.push_str("null"),
        Value::Object(o) => {
            let b = o.borrow();
            match &b.kind {
                ObjKind::Array(items) => {
                    let ptr = Rc::as_ptr(o) as usize;
                    if visited.contains(&ptr) || depth >= MAX_TO_STRING_DEPTH {
                        return;
                    }
                    visited.push(ptr);
                    let mut visited = std::mem::DropGuard::new(visited, |v| {
                        v.pop();
                    });
                    for (i, it) in items.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        if !matches!(it, Value::Undefined | Value::Null | Value::Uninit) {
                            to_string_into_inner(it, out, &mut visited, depth + 1);
                        }
                    }
                }
                ObjKind::Function(f) => {
                    let _ = write!(out, "function {}() {{ [native code] }}", f.name);
                }
                ObjKind::Native(n) => {
                    let _ = write!(out, "function {}() {{ [native code] }}", n.name);
                }
                ObjKind::Class(c) => {
                    let _ = write!(out, "class {} {{ }}", c.name);
                }
                ObjKind::Error => {
                    let name = match b.props.get("name") {
                        Some(PropSlot::Value(Value::Str(s))) => &**s,
                        _ => "Error",
                    };
                    let msg = match b.props.get("message") {
                        Some(PropSlot::Value(Value::Str(s))) => &**s,
                        _ => "",
                    };
                    out.push_str(name);
                    if !msg.is_empty() {
                        out.push_str(": ");
                        out.push_str(msg);
                    }
                }
                ObjKind::Regex(re) => {
                    let _ = write!(out, "/{}/{}", re.source, re.flags);
                }
                ObjKind::Map(_) => out.push_str("[object Map]"),
                ObjKind::Set(_) => out.push_str("[object Set]"),
                ObjKind::Plain => out.push_str("[object Object]"),
                ObjKind::Promise(pd) => {
                    let ptr = Rc::as_ptr(o) as usize;
                    if visited.contains(&ptr) || depth >= MAX_TO_STRING_DEPTH {
                        out.push_str("Promise { <circular> }");
                        return;
                    }
                    visited.push(ptr);
                    let mut visited = std::mem::DropGuard::new(visited, |v| {
                        v.pop();
                    });
                    match &pd.state {
                        PromiseState::Pending => out.push_str("Promise { <pending> }"),
                        PromiseState::Fulfilled(v) => {
                            out.push_str("Promise { ");
                            to_string_into_inner(v, out, &mut visited, depth + 1);
                            out.push_str(" }");
                        }
                        PromiseState::Rejected(v) => {
                            out.push_str("Promise { <rejected> ");
                            to_string_into_inner(v, out, &mut visited, depth + 1);
                            out.push_str(" }");
                        }
                    }
                }
            }
        }
    }
}

pub fn to_string_basic(v: &Value) -> String {
    if let Value::Str(s) = v {
        return s.to_string();
    }
    let mut out = String::new();
    to_string_into(v, &mut out);
    out
}

pub fn to_property_key_string(v: &Value) -> String {
    match v {
        Value::Str(s) => s.to_string(),
        Value::Number(n) => number_to_js_string(*n),
        other => to_string_basic(other),
    }
}

#[inline]
pub(crate) fn to_property_key_rc(v: &Value) -> Rc<str> {
    match v {
        Value::Str(s) => s.clone(),
        Value::Number(n) => {
            let mut buf = std::fmt::NumBuffer::new();
            if let Some(s) = try_format_fast_int(*n, &mut buf) {
                Rc::from(s)
            } else {
                with_str_buf_rc(|out| number_to_js_string_into(*n, out))
            }
        }
        other => with_str_buf_rc(|out| to_string_into(other, out)),
    }
}

#[inline]
pub(crate) fn with_property_key_str<R>(v: &Value, f: impl FnOnce(&str) -> R) -> R {
    match v {
        Value::Str(s) => f(s),
        Value::Number(n) => {
            let mut buf = std::fmt::NumBuffer::new();
            if let Some(s) = try_format_fast_int(*n, &mut buf) {
                f(s)
            } else {
                f(&number_to_js_string(*n))
            }
        }
        other => f(&to_string_basic(other)),
    }
}

#[inline]
pub(super) fn js_add(a: &Value, b: &Value) -> Value {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => Value::Number(*x + *y),
        (Value::Str(x), Value::Str(y)) => Value::Str(with_str_buf_rc(|buf| {
            buf.push_str(x);
            buf.push_str(y);
        })),
        (Value::Str(x), other) => Value::Str(with_str_buf_rc(|buf| {
            buf.push_str(x);
            to_string_into(other, buf);
        })),
        (other, Value::Str(y)) => Value::Str(with_str_buf_rc(|buf| {
            to_string_into(other, buf);
            buf.push_str(y);
        })),
        (Value::Object(_), _) | (_, Value::Object(_)) => {
            let pa = to_primitive(a);
            let pb = to_primitive(b);
            if matches!(pa, Value::Str(_)) || matches!(pb, Value::Str(_)) {
                Value::Str(with_str_buf_rc(|buf| {
                    to_string_into(&pa, buf);
                    to_string_into(&pb, buf);
                }))
            } else {
                Value::Number(to_number(&pa) + to_number(&pb))
            }
        }
        _ => Value::Number(to_number(a) + to_number(b)),
    }
}

/// `<` `>` `<=` `>=` 共通の比較。NaN が絡む場合は None（常に false になる）。
#[inline]
pub(super) fn js_compare(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::Str(x), Value::Str(y)) => Some(x.as_ref().cmp(y.as_ref())),
        (Value::Object(_), _) | (_, Value::Object(_)) => {
            let pa = to_primitive(a);
            let pb = to_primitive(b);
            if let (Value::Str(x), Value::Str(y)) = (&pa, &pb) {
                return Some(x.as_ref().cmp(y.as_ref()));
            }
            to_number(&pa).partial_cmp(&to_number(&pb))
        }
        _ => to_number(a).partial_cmp(&to_number(b)),
    }
}

/// `==` の主要規則（Symbol は非対応のため考慮しない）。
pub fn loose_eq(a: &Value, b: &Value) -> bool {
    use Value::*;
    match (a, b) {
        (Undefined | Null, Undefined | Null) => true,
        (Number(_), Number(_)) | (Str(_), Str(_)) | (Bool(_), Bool(_)) | (Object(_), Object(_)) => {
            strict_eq(a, b)
        }
        (Number(_), Str(_)) => to_number(a) == to_number(b),
        (Str(_), Number(_)) => to_number(a) == to_number(b),
        (Bool(_), _) => loose_eq(&Value::Number(to_number(a)), b),
        (_, Bool(_)) => loose_eq(a, &Value::Number(to_number(b))),
        (Object(_), Number(_) | Str(_)) => loose_eq(&to_primitive(a), b),
        (Number(_) | Str(_), Object(_)) => loose_eq(a, &to_primitive(b)),
        _ => false,
    }
}
