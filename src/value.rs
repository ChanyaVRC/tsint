//! ランタイム値の表現。
//!
//! 設計方針:
//! - プリミティブは `Value` に直接載せる（undefined/null/bool/f64/文字列）。
//!   文字列は不変（`Rc<str>`）。
//! - オブジェクト系（プレーンオブジェクト・配列・関数・クラス・Map/Set・
//!   エラー）はすべて `Rc<RefCell<ObjData>>` を共有する `Value::Object` に
//!   統一する。`ObjKind` で実体の種類を分岐する。
//! - ローカル変数スロットは内側クロージャから捕捉されるものだけを
//!   `Rc<RefCell<Value>>`（`LocalSlot::Boxed`）で持ち、非キャプチャ変数は
//!   ヒープ確保なしの `LocalSlot::Direct(Value)` として保持する（`crate::vm` 参照）。
//! - `Value::Uninit` は TDZ 判定専用の内部マーカー。JS コードから直接
//!   観測されることはない。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use crate::bytecode::Chunk;
use crate::hash::FastHashMap;

/// ネイティブ関数。`this` と引数を受け取り、戻り値または例外(throw)値を返す。
pub type NativeFn = Rc<dyn Fn(&mut crate::vm::Vm, Value, &[Value]) -> Result<Value, Value>>;

#[derive(Clone)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    Str(Rc<str>),
    Object(Rc<RefCell<ObjData>>),
    /// TDZ 用の内部マーカー（未初期化のローカル/アップバリュー）。
    Uninit,
}

impl Value {
    pub fn str(s: impl Into<Rc<str>>) -> Value {
        Value::Str(s.into())
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    pub fn as_object(&self) -> Option<&Rc<RefCell<ObjData>>> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    /// ToBoolean（JS 準拠の主要規則）。
    pub fn to_bool(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(s) => !s.is_empty(),
            Value::Object(_) => true,
            Value::Uninit => false,
        }
    }

    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Undefined => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::Str(_) => "string",
            Value::Uninit => "undefined",
            Value::Object(o) => match &o.borrow().kind {
                ObjKind::Function(_) | ObjKind::Native(_) | ObjKind::Class(_) => "function",
                _ => "object",
            },
        }
    }

    pub fn new_array(items: Vec<Value>) -> Value {
        Value::Object(Rc::new(RefCell::new(ObjData::new(ObjKind::Array(items)))))
    }

    pub fn new_plain_object() -> Value {
        Value::Object(Rc::new(RefCell::new(ObjData::new(ObjKind::Plain))))
    }

    pub fn native_fn(name: &str, arity: usize, f: NativeFn) -> Value {
        Value::Object(Rc::new(RefCell::new(ObjData::new(ObjKind::Native(
            Box::new(NativeObj {
                name: name.into(),
                arity,
                f,
                captures: Box::new([]),
                ctor_tag: None,
            }),
        )))))
    }

    pub(crate) fn native_ctor(
        name: &str,
        arity: usize,
        ctor_tag: BuiltinCtorTag,
        f: NativeFn,
    ) -> Value {
        Value::Object(Rc::new(RefCell::new(ObjData::new(ObjKind::Native(
            Box::new(NativeObj {
                name: name.into(),
                arity,
                f,
                captures: Box::new([]),
                ctor_tag: Some(ctor_tag),
            }),
        )))))
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Undefined => write!(f, "undefined"),
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Number(n) => write!(f, "{n}"),
            Value::Str(s) => write!(f, "{s:?}"),
            Value::Object(_) => write!(f, "[object]"),
            Value::Uninit => write!(f, "<uninit>"),
        }
    }
}

/// getter / setter のペア（まれなアクセサプロパティをヒープ間接化して `PropSlot` を 24B に保つ）。
#[derive(Clone)]
pub struct Accessor {
    pub get: Option<Value>,
    pub set: Option<Value>,
}

/// プロパティ値のスロット。アクセサ（getter/setter）と通常値を区別する。
#[derive(Clone)]
pub enum PropSlot {
    Value(Value),
    Accessor(Box<Accessor>),
}

/// `PropMap` が線形探索からハッシュ索引へ切り替えるプロパティ数の閾値。
/// 小さなオブジェクトは `HashMap` を確保せず（`index == None`）、`Vec` の
/// 線形探索のみでゼロ追加アロケーション・キャッシュフレンドリーに処理する。
const PROP_MAP_LINEAR_THRESHOLD: usize = 16;

/// 挿入順を保持するプロパティマップ。
///
/// - プロパティ数が `PROP_MAP_LINEAR_THRESHOLD` 以下の間は `entries` の線形探索のみ行い、
///   `index` は `None`（`Option<Box<HashMap<...>>>` のため追加コストは 1 ポインタ幅のみ、
///   ヒープ確保ゼロ）。
/// - 閾値を超えると遅延で `HashMap<Rc<str>, usize>` を構築し、探索・更新・削除を O(1) 化する。
/// - 索引ありの状態で削除されたスロットは `None`（トゥームストーン）として扱い、
///   トゥームストーンが半分以上に達したタイミングで圧縮・再構築することで
///   JS の挿入順と削除→再挿入（末尾移動）セマンティクスを厳密に保ちつつ償却 O(1) を達成する。
#[derive(Clone, Default)]
pub struct PropMap {
    entries: Vec<Option<(Rc<str>, PropSlot)>>,
    // Keep `PropMap` compact (1 pointer width when `None`) so `ObjData` stays 64B for small
    // objects below `PROP_MAP_LINEAR_THRESHOLD`, which make up the vast majority of JS objects.
    index: Option<Box<FastHashMap<Rc<str>, usize>>>,
}

impl PropMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cap: usize) -> Self {
        PropMap {
            entries: Vec::with_capacity(cap),
            index: None,
        }
    }

    #[inline]
    fn find_index(&self, key: &str) -> Option<usize> {
        if let Some(ref idx_map) = self.index {
            idx_map.get(key).copied()
        } else {
            self.entries
                .iter()
                .position(|e| matches!(e, Some((k, _)) if &**k == key))
        }
    }

    #[inline]
    pub(crate) fn find_index_rc(&self, key: &Rc<str>) -> Option<usize> {
        if let Some(ref idx_map) = self.index {
            idx_map.get(&**key).copied()
        } else {
            let key_str: &str = key;
            self.entries
                .iter()
                .position(|e| matches!(e, Some((k, _)) if Rc::ptr_eq(k, key) || &**k == key_str))
        }
    }

    #[inline]
    pub(crate) fn get_with_hint(&self, key: &Rc<str>, hint: usize) -> Option<(usize, &PropSlot)> {
        if let Some(Some((k, slot))) = self.entries.get(hint)
            && (Rc::ptr_eq(k, key) || **k == **key)
        {
            return Some((hint, slot));
        }
        let idx = self.find_index_rc(key)?;
        self.entries[idx].as_ref().map(|(_, v)| (idx, v))
    }

    #[inline]
    pub(crate) fn get_mut_with_hint(
        &mut self,
        key: &Rc<str>,
        hint: usize,
    ) -> Option<(usize, &mut PropSlot)> {
        if let Some(Some((k, _))) = self.entries.get(hint)
            && (Rc::ptr_eq(k, key) || **k == **key)
        {
            return self.entries[hint].as_mut().map(|(_, v)| (hint, v));
        }
        let idx = self.find_index_rc(key)?;
        self.entries[idx].as_mut().map(|(_, v)| (idx, v))
    }

    #[inline]
    pub(crate) fn set_value_returning_idx(&mut self, key: Rc<str>, value: Value) -> usize {
        self.set_slot_returning_idx(key, PropSlot::Value(value))
    }

    #[inline]
    fn set_slot_returning_idx(&mut self, key: Rc<str>, slot: PropSlot) -> usize {
        if let Some(idx) = self.find_index_rc(&key) {
            if let Some((_, existing)) = &mut self.entries[idx] {
                *existing = slot;
            }
            idx
        } else {
            self.push_new(key, slot)
        }
    }

    fn build_index(&mut self) {
        let mut map =
            FastHashMap::with_capacity_and_hasher(self.entries.len() * 2, Default::default());
        for (i, entry) in self.entries.iter().enumerate() {
            if let Some((k, _)) = entry {
                map.insert(k.clone(), i);
            }
        }
        self.index = Some(Box::new(map));
    }

    fn push_new(&mut self, key: Rc<str>, slot: PropSlot) -> usize {
        let new_idx = self.entries.len();
        if let Some(ref mut idx_map) = self.index {
            idx_map.insert(key.clone(), new_idx);
            self.entries.push(Some((key, slot)));
        } else {
            self.entries.push(Some((key, slot)));
            if self.entries.len() > PROP_MAP_LINEAR_THRESHOLD {
                self.build_index();
            }
        }
        new_idx
    }

    fn maybe_compact(&mut self) {
        let live_len = self.len();
        if live_len == 0 {
            self.entries.clear();
            self.index = None;
            return;
        }
        let drop_index = live_len <= PROP_MAP_LINEAR_THRESHOLD / 2;
        if drop_index
            || (self.entries.len() > PROP_MAP_LINEAR_THRESHOLD
                && live_len * 2 <= self.entries.len())
        {
            self.entries.retain(|e| e.is_some());
            if drop_index {
                self.index = None;
            } else if let Some(ref mut idx_map) = self.index {
                idx_map.clear();
                for (i, entry) in self.entries.iter().enumerate() {
                    if let Some((k, _)) = entry {
                        idx_map.insert(k.clone(), i);
                    }
                }
            }
        }
    }

    #[inline]
    pub fn get(&self, key: &str) -> Option<&PropSlot> {
        let idx = self.find_index(key)?;
        self.entries[idx].as_ref().map(|(_, v)| v)
    }

    #[inline]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut PropSlot> {
        let idx = self.find_index(key)?;
        self.entries[idx].as_mut().map(|(_, v)| v)
    }

    #[inline]
    pub fn set_value(&mut self, key: Rc<str>, value: Value) {
        self.set_slot_returning_idx(key, PropSlot::Value(value));
    }

    pub fn set_slot(&mut self, key: Rc<str>, slot: PropSlot) {
        self.set_slot_returning_idx(key, slot);
    }

    pub fn define_accessor(&mut self, key: Rc<str>, is_get: bool, f: Value) {
        let mk_acc = |f: Value| {
            let (get, set) = if is_get {
                (Some(f), None)
            } else {
                (None, Some(f))
            };
            PropSlot::Accessor(Box::new(Accessor { get, set }))
        };
        if let Some(idx) = self.find_index_rc(&key) {
            if let Some((_, slot)) = &mut self.entries[idx] {
                match slot {
                    PropSlot::Accessor(acc) => {
                        if is_get {
                            acc.get = Some(f);
                        } else {
                            acc.set = Some(f);
                        }
                    }
                    _ => *slot = mk_acc(f),
                }
            }
            return;
        }
        self.push_new(key, mk_acc(f));
    }

    pub fn delete(&mut self, key: &str) -> bool {
        if let Some(ref mut idx_map) = self.index {
            if let Some(idx) = idx_map.remove(key) {
                self.entries[idx] = None;
                self.maybe_compact();
                true
            } else {
                false
            }
        } else if let Some(idx) = self
            .entries
            .iter()
            .position(|e| matches!(e, Some((k, _)) if &**k == key))
        {
            self.entries.remove(idx);
            true
        } else {
            false
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &Rc<str>> {
        self.entries
            .iter()
            .filter_map(|e| e.as_ref().map(|(k, _)| k))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Rc<str>, &PropSlot)> {
        self.entries
            .iter()
            .filter_map(|e| e.as_ref().map(|(k, v)| (k, v)))
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.index {
            Some(m) => m.len(),
            None => self.entries.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.index = None;
    }
}

/// クラス／プロトタイプ相当。`ObjData::proto` で連鎖する。
pub type ObjRef = Rc<RefCell<ObjData>>;

thread_local! {
    /// 深い連結構造の解放が Rust コールスタックを再帰消費してスタックオーバーフローするのを
    /// 防ぐためのスレッドローカル反復解放キュー（T-5）。
    static DROP_QUEUE: RefCell<Vec<ObjRef>> = const { RefCell::new(Vec::new()) };
    static DROPPING: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn extract_value_obj(v: &mut Value, push: &mut impl FnMut(ObjRef)) {
    if matches!(v, Value::Object(_))
        && let Value::Object(o) = std::mem::replace(v, Value::Undefined)
    {
        push(o);
    }
}

fn extract_upvalues_objs(upvalues: Rc<Vec<Rc<RefCell<Value>>>>, push: &mut impl FnMut(ObjRef)) {
    if let Ok(cells) = Rc::try_unwrap(upvalues) {
        for cell in cells {
            if let Ok(rc) = Rc::try_unwrap(cell) {
                let mut v = rc.into_inner();
                extract_value_obj(&mut v, push);
            }
        }
    }
}

fn extract_fn_objs(fo: Rc<FunctionObj>, push: &mut impl FnMut(ObjRef)) {
    if let Ok(f) = Rc::try_unwrap(fo) {
        extract_upvalues_objs(f.upvalues, push);
    }
}

fn extract_frame_objs(mut frame: crate::vm::Frame, push: &mut impl FnMut(ObjRef)) {
    for mut v in frame.stack.drain(..) {
        extract_value_obj(&mut v, push);
    }
    for slot in frame.locals.drain(..) {
        match slot {
            crate::vm::LocalSlot::Direct(mut v) => extract_value_obj(&mut v, push),
            crate::vm::LocalSlot::Boxed(cell) => {
                if let Ok(rc) = Rc::try_unwrap(cell) {
                    let mut v = rc.into_inner();
                    extract_value_obj(&mut v, push);
                }
            }
        }
    }
    extract_upvalues_objs(frame.upvalues, push);
    if let Ok(args) = Rc::try_unwrap(frame.raw_args) {
        for mut v in args {
            extract_value_obj(&mut v, push);
        }
    }
}

pub struct ObjData {
    pub kind: ObjKind,
    pub props: PropMap,
    pub proto: Option<ObjRef>,
}

impl ObjData {
    pub fn new(kind: ObjKind) -> Self {
        ObjData {
            kind,
            props: PropMap::new(),
            proto: None,
        }
    }

    pub(crate) fn with_props_cap(kind: ObjKind, cap: usize) -> Self {
        ObjData {
            kind,
            props: PropMap::with_capacity(cap),
            proto: None,
        }
    }

    fn drain_child_objs(&mut self, push: &mut impl FnMut(ObjRef)) {
        if let Some(p) = self.proto.take() {
            push(p);
        }
        if !self.props.entries.is_empty() {
            for (_, slot) in self.props.entries.drain(..).flatten() {
                match slot {
                    PropSlot::Value(mut v) => extract_value_obj(&mut v, push),
                    PropSlot::Accessor(mut acc) => {
                        if let Some(mut v) = acc.get.take() {
                            extract_value_obj(&mut v, push);
                        }
                        if let Some(mut v) = acc.set.take() {
                            extract_value_obj(&mut v, push);
                        }
                    }
                }
            }
            self.props.index = None;
        }
        match std::mem::replace(&mut self.kind, ObjKind::Plain) {
            ObjKind::Plain | ObjKind::Error | ObjKind::Regex(_) => {}
            ObjKind::Array(items) => {
                for mut v in items {
                    extract_value_obj(&mut v, push);
                }
            }
            ObjKind::Map(m) => {
                for (mut k, mut v) in m.entries.into_iter().flatten() {
                    extract_value_obj(&mut k, push);
                    extract_value_obj(&mut v, push);
                }
            }
            ObjKind::Set(s) => {
                for mut v in s.values.into_iter().flatten() {
                    extract_value_obj(&mut v, push);
                }
            }
            ObjKind::Function(fo) => extract_fn_objs(fo, push),
            ObjKind::Native(n) => {
                for o in Vec::from(n.captures) {
                    push(o);
                }
            }
            ObjKind::Class(mut cd) => {
                push(cd.prototype);
                if let Some(ctor) = cd.ctor.take() {
                    extract_fn_objs(ctor, push);
                }
                if let Some(fields) = Rc::get_mut(&mut cd.instance_fields) {
                    for (_, init) in fields.iter_mut() {
                        if let Some(fo) = init.take() {
                            extract_fn_objs(fo, push);
                        }
                    }
                }
            }
            ObjKind::Promise(pd) => {
                match pd.state {
                    PromiseState::Pending => {}
                    PromiseState::Fulfilled(mut v) | PromiseState::Rejected(mut v) => {
                        extract_value_obj(&mut v, push);
                    }
                }
                for r in pd.reactions {
                    match r {
                        PromiseReaction::Then {
                            mut on_fulfilled,
                            mut on_rejected,
                            result_promise,
                        } => {
                            if let Some(mut v) = on_fulfilled.take() {
                                extract_value_obj(&mut v, push);
                            }
                            if let Some(mut v) = on_rejected.take() {
                                extract_value_obj(&mut v, push);
                            }
                            push(result_promise);
                        }
                        PromiseReaction::Await(cont) => {
                            push(cont.owner_promise);
                            for frame in cont.frames {
                                extract_frame_objs(frame, push);
                            }
                        }
                    }
                }
            }
        }
    }
}

impl Drop for ObjData {
    fn drop(&mut self) {
        if self.proto.is_none()
            && self.props.entries.is_empty()
            && matches!(
                self.kind,
                ObjKind::Plain | ObjKind::Error | ObjKind::Regex(_)
            )
        {
            return;
        }
        let mut pushed_any = false;
        let push_to_tls = &mut |o: ObjRef| {
            let queued = DROP_QUEUE
                .try_with(|q| {
                    q.borrow_mut().push(o);
                    true
                })
                .unwrap_or(false);
            if queued {
                pushed_any = true;
            }
        };
        self.drain_child_objs(push_to_tls);
        if !pushed_any {
            return;
        }
        let already_dropping = DROPPING.try_with(|d| d.replace(true)).unwrap_or(true);
        if already_dropping {
            return;
        }
        let _guard = std::mem::DropGuard::new((), |()| {
            let _ = DROP_QUEUE.try_with(|q| {
                if let Ok(mut v) = q.try_borrow_mut()
                    && v.capacity() > 4096
                {
                    v.shrink_to(1024);
                }
            });
            let _ = DROPPING.try_with(|d| d.set(false));
        });
        loop {
            let next = DROP_QUEUE.try_with(|q| q.borrow_mut().pop()).ok().flatten();
            let Some(obj) = next else {
                break;
            };
            if Rc::strong_count(&obj) == 1
                && let Ok(mut b) = obj.try_borrow_mut()
            {
                b.drain_child_objs(&mut |child| {
                    let _ = DROP_QUEUE.try_with(|q| q.borrow_mut().push(child));
                });
            }
            drop(obj);
        }
    }
}

/// `instanceof` で組み込みコンストラクタを判定するためのタグ（T-7）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinCtorTag {
    Object,
    Function,
    Array,
    Map,
    Set,
    Promise,
    RegExp,
    Date,
    Error,
    TypeError,
    RangeError,
    ReferenceError,
    SyntaxError,
}

#[derive(Clone)]
pub struct NativeObj {
    pub name: Rc<str>,
    pub arity: usize,
    pub f: NativeFn,
    /// ビルトイン（Promise の resolve/reject/finally 等）が Rust クロージャ内に
    /// Weak で参照している JS オブジェクトの強い参照を GC から可視化するためのリスト。
    pub(crate) captures: Box<[ObjRef]>,
    pub(crate) ctor_tag: Option<BuiltinCtorTag>,
}

/// バイトコード関数（クロージャ）。
pub struct FunctionObj {
    pub name: Rc<str>,
    pub chunk: Rc<Chunk>,
    pub upvalues: Rc<Vec<Rc<RefCell<Value>>>>,
    pub is_arrow: bool,
    /// `async function`/`async () => {}`/`async` メソッド。呼び出すと本体を
    /// 即座には実行せず、専用のフレーム列（タスク）で駆動して Promise を返す
    /// （`crate::vm` の `spawn_async_task_from_function` 参照）。
    pub is_async: bool,
}

/// `MapData`/`SetData` が線形探索からハッシュ索引へ切り替える要素数の閾値。
const MAP_LINEAR_THRESHOLD: usize = 16;

/// `same_value_zero` と 100% 同じ等価性を持つ `MapData`/`SetData` 索引キー。
/// オブジェクトは生ポインタ (`Rc::as_ptr`) のみを保持するため、`Rc::strong_count`
/// を増やさず循環参照 GC と一切干渉しない（実体の強参照は `entries`/`values` 側が保持）。
#[derive(Clone, PartialEq, Eq, Hash)]
enum MapKey {
    Undefined,
    Null,
    Bool(bool),
    /// `-0.0` は `+0.0` に正規化し、すべての `NaN` は単一のビット表現に正規化する。
    Number(u64),
    Str(Rc<str>),
    Object(usize),
    Uninit,
}

impl MapKey {
    #[inline]
    fn from_value(v: &Value) -> Self {
        match v {
            Value::Undefined => MapKey::Undefined,
            Value::Null => MapKey::Null,
            Value::Bool(b) => MapKey::Bool(*b),
            Value::Number(n) => {
                let bits = if n.is_nan() {
                    f64::NAN.to_bits()
                } else if *n == 0.0 {
                    0.0f64.to_bits()
                } else {
                    n.to_bits()
                };
                MapKey::Number(bits)
            }
            Value::Str(s) => MapKey::Str(s.clone()),
            Value::Object(o) => MapKey::Object(Rc::as_ptr(o) as usize),
            Value::Uninit => MapKey::Uninit,
        }
    }
}

type ValIndex = Option<Box<FastHashMap<MapKey, usize>>>;

/// 挿入順を保持する Map ストレージ。要素数が少ない間は線形探索のみで追加確保ゼロ、
/// 閾値を超えると遅延ハッシュ索引＋トゥームストーン圧縮で `find`/`set`/`delete` を償却 O(1) 化する。
#[derive(Default)]
pub struct MapData {
    entries: Vec<Option<(Value, Value)>>,
    index: ValIndex,
}

impl MapData {
    #[inline]
    pub fn len(&self) -> usize {
        if let Some(ref idx_map) = self.index {
            idx_map.len()
        } else {
            self.entries.len()
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &(Value, Value)> {
        self.entries.iter().flatten()
    }

    #[inline]
    pub fn find(&self, key: &Value) -> Option<usize> {
        if let Some(ref idx_map) = self.index {
            idx_map.get(&MapKey::from_value(key)).copied()
        } else {
            self.entries
                .iter()
                .position(|e| matches!(e, Some((k, _)) if same_value_zero(k, key)))
        }
    }

    #[inline]
    pub fn get(&self, key: &Value) -> Option<&Value> {
        let idx = self.find(key)?;
        self.entries[idx].as_ref().map(|(_, v)| v)
    }

    fn build_index(&mut self) {
        let mut map =
            FastHashMap::with_capacity_and_hasher(self.entries.len() * 2, Default::default());
        for (i, entry) in self.entries.iter().enumerate() {
            if let Some((k, _)) = entry {
                map.insert(MapKey::from_value(k), i);
            }
        }
        self.index = Some(Box::new(map));
    }

    fn maybe_compact(&mut self) {
        let live_len = self.len();
        if live_len == 0 {
            self.entries.clear();
            self.index = None;
            return;
        }
        let drop_index = live_len <= MAP_LINEAR_THRESHOLD / 2;
        if drop_index
            || (self.entries.len() > MAP_LINEAR_THRESHOLD && live_len * 2 <= self.entries.len())
        {
            self.entries.retain(Option::is_some);
            if drop_index {
                self.index = None;
            } else if let Some(ref mut idx_map) = self.index {
                idx_map.clear();
                for (i, entry) in self.entries.iter().enumerate() {
                    if let Some((k, _)) = entry {
                        idx_map.insert(MapKey::from_value(k), i);
                    }
                }
            }
        }
    }

    pub fn set(&mut self, key: Value, val: Value) {
        if let Some(ref mut idx_map) = self.index {
            let mk = MapKey::from_value(&key);
            if let Some(&i) = idx_map.get(&mk) {
                if let Some((_, existing)) = &mut self.entries[i] {
                    *existing = val;
                }
            } else {
                let idx = self.entries.len();
                self.entries.push(Some((key, val)));
                idx_map.insert(mk, idx);
            }
            return;
        }
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| matches!(e, Some((k, _)) if same_value_zero(k, &key)))
        {
            if let Some((_, existing)) = &mut self.entries[i] {
                *existing = val;
            }
        } else {
            self.entries.push(Some((key, val)));
            if self.entries.len() > MAP_LINEAR_THRESHOLD {
                self.build_index();
            }
        }
    }

    pub fn delete(&mut self, key: &Value) -> bool {
        if let Some(ref mut idx_map) = self.index {
            if let Some(idx) = idx_map.remove(&MapKey::from_value(key)) {
                self.entries[idx] = None;
                self.maybe_compact();
                true
            } else {
                false
            }
        } else if let Some(idx) = self
            .entries
            .iter()
            .position(|e| matches!(e, Some((k, _)) if same_value_zero(k, key)))
        {
            self.entries.remove(idx);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.index = None;
    }
}

/// 挿入順を保持する Set ストレージ。閾値超過時は遅延ハッシュ索引＋トゥームストーン圧縮で償却 O(1) 化する。
#[derive(Default)]
pub struct SetData {
    values: Vec<Option<Value>>,
    index: ValIndex,
}

impl SetData {
    #[inline]
    pub fn len(&self) -> usize {
        if let Some(ref idx_map) = self.index {
            idx_map.len()
        } else {
            self.values.len()
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.values.iter().flatten()
    }

    #[inline]
    pub fn find(&self, v: &Value) -> Option<usize> {
        if let Some(ref idx_map) = self.index {
            idx_map.get(&MapKey::from_value(v)).copied()
        } else {
            self.values
                .iter()
                .position(|x| matches!(x, Some(x) if same_value_zero(x, v)))
        }
    }

    fn build_index(&mut self) {
        let mut map =
            FastHashMap::with_capacity_and_hasher(self.values.len() * 2, Default::default());
        for (i, entry) in self.values.iter().enumerate() {
            if let Some(v) = entry {
                map.insert(MapKey::from_value(v), i);
            }
        }
        self.index = Some(Box::new(map));
    }

    fn maybe_compact(&mut self) {
        let live_len = self.len();
        if live_len == 0 {
            self.values.clear();
            self.index = None;
            return;
        }
        let drop_index = live_len <= MAP_LINEAR_THRESHOLD / 2;
        if drop_index
            || (self.values.len() > MAP_LINEAR_THRESHOLD && live_len * 2 <= self.values.len())
        {
            self.values.retain(Option::is_some);
            if drop_index {
                self.index = None;
            } else if let Some(ref mut idx_map) = self.index {
                idx_map.clear();
                for (i, entry) in self.values.iter().enumerate() {
                    if let Some(v) = entry {
                        idx_map.insert(MapKey::from_value(v), i);
                    }
                }
            }
        }
    }

    pub fn add(&mut self, v: Value) {
        if let Some(ref mut idx_map) = self.index {
            let mk = MapKey::from_value(&v);
            if let std::collections::hash_map::Entry::Vacant(e) = idx_map.entry(mk) {
                let idx = self.values.len();
                self.values.push(Some(v));
                e.insert(idx);
            }
            return;
        }
        if !self
            .values
            .iter()
            .any(|x| matches!(x, Some(x) if same_value_zero(x, &v)))
        {
            self.values.push(Some(v));
            if self.values.len() > MAP_LINEAR_THRESHOLD {
                self.build_index();
            }
        }
    }

    pub fn delete(&mut self, v: &Value) -> bool {
        if let Some(ref mut idx_map) = self.index {
            if let Some(idx) = idx_map.remove(&MapKey::from_value(v)) {
                self.values[idx] = None;
                self.maybe_compact();
                true
            } else {
                false
            }
        } else if let Some(idx) = self
            .values
            .iter()
            .position(|x| matches!(x, Some(x) if same_value_zero(x, v)))
        {
            self.values.remove(idx);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.values.clear();
        self.index = None;
    }
}

pub enum ObjKind {
    Plain,
    Array(Vec<Value>),
    Function(Rc<FunctionObj>),
    Native(Box<NativeObj>),
    /// クラス本体。`Value::Object` 自身が呼び出し可能なコンストラクタを兼ねる。
    Class(Box<ClassData>),
    Map(Box<MapData>),
    Set(Box<SetData>),
    /// Error 系オブジェクト（`message`/`name` は props に格納。マーカーのみ）。
    Error,
    /// 正規表現（`crate::regex` 参照）。
    Regex(Rc<crate::regex::Regex>),
    /// Promise。状態と pending 中の反応（reaction）を保持する。
    Promise(Box<PromiseData>),
}

/// Promise の 3 状態。
pub enum PromiseState {
    Pending,
    Fulfilled(Value),
    Rejected(Value),
}

/// pending 中に登録された「解決/棄却時にやること」。
/// `.then`/`.catch`/`.finally` はハンドラ呼び出し＋新しい Promise の解決、
/// `await` は中断していたフレーム列の再開として扱う。
pub enum PromiseReaction {
    Then {
        on_fulfilled: Option<Value>,
        on_rejected: Option<Value>,
        result_promise: ObjRef,
    },
    Await(AwaitContinuation),
}

/// `await` で中断した実行単位（1 回の async 関数呼び出し、またはモジュール
/// トップレベル）の継続。`frames` は中断時点のフレーム列そのもの
/// （`Vm.frames` を丸ごと `std::mem::take` したもの）。
pub struct AwaitContinuation {
    pub frames: Vec<crate::vm::Frame>,
    /// この継続が属するタスク全体が完了した時に確定させる Promise
    /// （async 関数自身の戻り値 Promise、またはモジュールトップレベル用の
    /// 内部 Promise）。
    pub owner_promise: ObjRef,
}

pub struct PromiseData {
    pub state: PromiseState,
    pub reactions: Vec<PromiseReaction>,
    /// 一度でも `.then`/`.catch`/`.finally`/`await` の対象になったかどうか。
    /// reject 時にこれが false のままだと「未捕捉の reject」としてホストへ
    /// 報告する（`Vm::run_event_loop` 参照）。
    pub handled: bool,
}

impl PromiseData {
    pub fn pending() -> Self {
        PromiseData {
            state: PromiseState::Pending,
            reactions: Vec::new(),
            handled: false,
        }
    }
}

pub type InstanceFields = Rc<[(Rc<str>, Option<Rc<FunctionObj>>)]>;

pub struct ClassData {
    pub name: Rc<str>,
    pub ctor: Option<Rc<FunctionObj>>,
    /// インスタンス用プロトタイプオブジェクト（メソッド/getter/setter を保持）。
    pub prototype: ObjRef,
    /// インスタンスフィールド初期化子（`new` のたびに `this` = 新インスタンスで呼ぶ）。
    pub instance_fields: InstanceFields,
}

/// SameValueZero（Map/Set のキー比較・Array.includes に使用）。
pub fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            if x.is_nan() && y.is_nan() {
                true
            } else {
                x == y
            }
        }
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => Rc::ptr_eq(x, y),
        (Value::Uninit, Value::Uninit) => true,
        _ => false,
    }
}

/// === strict equality（Uninit は現れない前提）。
pub fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y, // NaN !== NaN は f64 の PartialEq が自然に満たす
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num_of(slot: Option<&PropSlot>) -> Option<f64> {
        match slot {
            Some(PropSlot::Value(Value::Number(n))) => Some(*n),
            _ => None,
        }
    }

    fn key_vec(m: &PropMap) -> Vec<String> {
        m.keys().map(|k| k.to_string()).collect()
    }

    #[test]
    fn propmap_small_object_fast_path_preserves_js_order_and_zero_index() {
        let mut m = PropMap::new();
        assert!(m.is_empty());
        assert!(m.index.is_none());

        for i in 0..PROP_MAP_LINEAR_THRESHOLD {
            m.set_value(Rc::from(format!("k{i}")), Value::Number(i as f64));
        }
        assert_eq!(m.len(), PROP_MAP_LINEAR_THRESHOLD);
        assert!(
            m.index.is_none(),
            "閾値以下のオブジェクトは HashMap を確保しないべき"
        );

        // 既存キーの更新は挿入順を変えない
        m.set_value(Rc::from("k2"), Value::Number(200.0));
        assert_eq!(num_of(m.get("k2")), Some(200.0));
        assert_eq!(m.len(), PROP_MAP_LINEAR_THRESHOLD);

        // 削除して再挿入すると末尾に移動する（JS 仕様）
        assert!(m.delete("k2"));
        assert!(!m.delete("k2"));
        assert!(m.get("k2").is_none());
        assert_eq!(m.len(), PROP_MAP_LINEAR_THRESHOLD - 1);

        m.set_value(Rc::from("k2"), Value::Number(201.0));
        assert_eq!(m.len(), PROP_MAP_LINEAR_THRESHOLD);
        assert!(m.index.is_none());

        let mut expected: Vec<String> = (0..PROP_MAP_LINEAR_THRESHOLD)
            .filter(|&i| i != 2)
            .map(|i| format!("k{i}"))
            .collect();
        expected.push("k2".to_string());
        assert_eq!(key_vec(&m), expected);
    }

    #[test]
    fn propmap_large_object_transitions_to_index_and_preserves_js_semantics() {
        let mut m = PropMap::new();
        let n = 64;
        for i in 0..n {
            m.set_value(Rc::from(format!("p{i}")), Value::Number(i as f64));
        }
        assert!(m.index.is_some());
        assert_eq!(m.len(), n);

        // 更新は順序を変えない
        m.set_value(Rc::from("p10"), Value::Number(999.0));
        assert_eq!(num_of(m.get("p10")), Some(999.0));
        assert_eq!(m.len(), n);

        // get_mut 経由の更新
        if let Some(PropSlot::Value(v)) = m.get_mut("p20") {
            *v = Value::Number(888.0);
        } else {
            panic!("p20 should exist");
        }
        assert_eq!(num_of(m.get("p20")), Some(888.0));

        // 削除 → 再挿入で末尾に移動
        assert!(m.delete("p0"));
        assert!(m.delete("p15"));
        assert!(m.delete("p63"));
        assert!(!m.delete("nonexistent"));
        assert_eq!(m.len(), n - 3);
        assert!(m.get("p0").is_none());
        assert!(m.get("p15").is_none());
        assert!(m.get("p63").is_none());

        m.set_value(Rc::from("p15"), Value::Number(1500.0));
        m.set_slot(Rc::from("p0"), PropSlot::Value(Value::Number(1000.0)));
        assert_eq!(m.len(), n - 1);

        let mut expected: Vec<String> = (0..n)
            .filter(|&i| i != 0 && i != 15 && i != 63)
            .map(|i| format!("p{i}"))
            .collect();
        expected.push("p15".to_string());
        expected.push("p0".to_string());
        assert_eq!(key_vec(&m), expected);

        // iter() も同じ順序と値を持つ
        let iter_keys: Vec<String> = m.iter().map(|(k, _)| k.to_string()).collect();
        assert_eq!(iter_keys, expected);
    }

    #[test]
    fn propmap_compacts_after_heavy_deletions_and_clone_is_independent() {
        let mut m = PropMap::new();
        for i in 0..200 {
            m.set_value(Rc::from(format!("k{i}")), Value::Number(i as f64));
        }
        assert!(m.index.is_some());

        // 150 個削除して圧縮を発火させる（残り 50 個、まだ indexed）
        for i in 0..150 {
            assert!(m.delete(&format!("k{i}")));
        }
        assert_eq!(m.len(), 50);
        assert!(m.index.is_some());
        assert!(
            m.entries.len() < 120,
            "圧縮されているべき: {}",
            m.entries.len()
        );

        let expected_50: Vec<String> = (150..200).map(|i| format!("k{i}")).collect();
        assert_eq!(key_vec(&m), expected_50);

        // Clone が独立しており元のマップと干渉しない
        let mut cloned = m.clone();
        cloned.set_value(Rc::from("k150"), Value::Number(-1.0));
        assert!(cloned.delete("k151"));
        assert_eq!(num_of(m.get("k150")), Some(150.0));
        assert_eq!(num_of(m.get("k151")), Some(151.0));
        assert_eq!(num_of(cloned.get("k150")), Some(-1.0));
        assert!(cloned.get("k151").is_none());

        // さらに削除してヒステリシス閾値（PROP_MAP_LINEAR_THRESHOLD / 2 = 8）以下まで減らすと index が解放される
        for i in 150..192 {
            assert!(m.delete(&format!("k{i}")));
        }
        assert_eq!(m.len(), 8);
        assert!(m.index.is_none());
        let expected_8: Vec<String> = (192..200).map(|i| format!("k{i}")).collect();
        assert_eq!(key_vec(&m), expected_8);

        // 全削除
        for i in 192..200 {
            assert!(m.delete(&format!("k{i}")));
        }
        assert!(m.is_empty());
        assert!(m.index.is_none());
    }

    #[test]
    fn propmap_define_accessor_updates_in_place_without_duplicating_key() {
        let mut m = PropMap::new();
        for i in 0..24 {
            m.set_value(Rc::from(format!("k{i}")), Value::Number(i as f64));
        }
        m.define_accessor(Rc::from("k5"), true, Value::Bool(true));
        m.define_accessor(Rc::from("k5"), false, Value::Bool(false));
        assert_eq!(m.len(), 24);
        assert_eq!(key_vec(&m)[5], "k5");
        match m.get("k5") {
            Some(PropSlot::Accessor(acc))
                if matches!(
                    (&acc.get, &acc.set),
                    (Some(Value::Bool(true)), Some(Value::Bool(false)))
                ) => {}
            _ => panic!("expected getter+setter accessor at k5"),
        }
    }

    #[test]
    fn propmap_2000_properties_correctness_and_order() {
        let mut m = PropMap::new();
        let count = 2000usize;
        for i in 0..count {
            m.set_value(Rc::from(format!("prop_{i}")), Value::Number(i as f64));
        }
        assert_eq!(m.len(), count);
        assert!(m.index.is_some());

        // 全件 O(1) 探索確認
        for i in 0..count {
            assert_eq!(num_of(m.get(&format!("prop_{i}"))), Some(i as f64));
        }

        // 偶数キーを更新し、3 の倍数のキーを削除して再挿入
        for i in (0..count).step_by(2) {
            m.set_value(
                Rc::from(format!("prop_{i}")),
                Value::Number((i * 10) as f64),
            );
        }
        for i in (0..count).step_by(3) {
            assert!(m.delete(&format!("prop_{i}")));
        }
        for i in (0..count).step_by(3) {
            m.set_value(
                Rc::from(format!("prop_{i}")),
                Value::Number((i + 100_000) as f64),
            );
        }

        assert_eq!(m.len(), count);
        let mut expected = Vec::with_capacity(count);
        for i in 0..count {
            if i % 3 != 0 {
                expected.push(format!("prop_{i}"));
            }
        }
        for i in (0..count).step_by(3) {
            expected.push(format!("prop_{i}"));
        }
        assert_eq!(key_vec(&m), expected);
        for i in 0..count {
            let want = if i % 3 == 0 {
                (i + 100_000) as f64
            } else if i % 2 == 0 {
                (i * 10) as f64
            } else {
                i as f64
            };
            assert_eq!(num_of(m.get(&format!("prop_{i}"))), Some(want));
        }
    }

    #[test]
    fn map_and_set_indexed_same_value_zero_and_order() {
        let mut map = MapData::default();
        let mut set = SetData::default();
        let obj1 = Value::new_plain_object();
        let obj2 = Value::new_plain_object();

        for i in 0..100 {
            let k = Value::str(format!("k{i}"));
            map.set(k.clone(), Value::Number(i as f64));
            set.add(k);
        }
        assert!(map.index.is_some());
        assert!(set.index.is_some());

        // SameValueZero: -0.0 === +0.0, NaN === NaN, object identity
        map.set(Value::Number(-0.0), Value::Number(1.0));
        map.set(Value::Number(0.0), Value::Number(2.0));
        map.set(Value::Number(f64::NAN), Value::Number(42.0));
        map.set(obj1.clone(), Value::Number(7.0));
        assert_eq!(
            map.get(&Value::Number(0.0)).map(|v| match v {
                Value::Number(n) => *n,
                _ => -1.0,
            }),
            Some(2.0)
        );
        assert_eq!(
            map.get(&Value::Number(f64::NAN)).map(|v| match v {
                Value::Number(n) => *n,
                _ => -1.0,
            }),
            Some(42.0)
        );
        assert!(map.find(&obj1).is_some());
        assert!(map.find(&obj2).is_none());

        // Delete & re-insert moves to end
        assert!(map.delete(&Value::str("k10")));
        assert!(!map.delete(&Value::str("k10")));
        assert!(map.find(&Value::str("k10")).is_none());
        map.set(Value::str("k10"), Value::Number(999.0));
        assert!(matches!(
            map.iter().last(),
            Some((Value::Str(k), Value::Number(n))) if &**k == "k10" && *n == 999.0
        ));

        // Set SameValueZero & delete
        set.add(Value::Number(-0.0));
        set.add(Value::Number(0.0));
        set.add(Value::Number(f64::NAN));
        set.add(Value::Number(f64::NAN));
        assert!(set.find(&Value::Number(0.0)).is_some());
        assert!(set.find(&Value::Number(f64::NAN)).is_some());
        let len_before = set.len();
        assert!(set.delete(&Value::str("k5")));
        assert_eq!(set.len(), len_before - 1);
        assert!(set.find(&Value::str("k5")).is_none());

        map.clear();
        set.clear();
        assert!(map.is_empty() && map.index.is_none());
        assert!(set.is_empty() && set.index.is_none());
    }

    #[test]
    fn map_and_set_tombstone_compaction_and_bulk_delete() {
        let mut map = MapData::default();
        let mut set = SetData::default();
        for i in 0..2000 {
            let k = Value::Number(i as f64);
            map.set(k.clone(), Value::Number((i * 2) as f64));
            set.add(k);
        }
        assert!(map.index.is_some());
        assert!(set.index.is_some());

        // Delete 1995 items from front: triggers compaction and eventually drops index
        for i in 0..1995 {
            let k = Value::Number(i as f64);
            assert!(map.delete(&k));
            assert!(set.delete(&k));
        }
        assert_eq!(map.len(), 5);
        assert_eq!(set.len(), 5);
        assert!(map.index.is_none());
        assert!(set.index.is_none());
        assert_eq!(map.entries.len(), 5);
        assert_eq!(set.values.len(), 5);

        // Verify order preserved and re-insert appends to end
        map.set(Value::Number(0.0), Value::Number(99.0));
        set.add(Value::Number(0.0));
        let m_keys: Vec<f64> = map
            .iter()
            .map(|(k, _)| match k {
                Value::Number(n) => *n,
                _ => -1.0,
            })
            .collect();
        let s_vals: Vec<f64> = set
            .iter()
            .map(|v| match v {
                Value::Number(n) => *n,
                _ => -1.0,
            })
            .collect();
        assert_eq!(m_keys, vec![1995.0, 1996.0, 1997.0, 1998.0, 1999.0, 0.0]);
        assert_eq!(s_vals, vec![1995.0, 1996.0, 1997.0, 1998.0, 1999.0, 0.0]);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn obj_data_compact_layout() {
        assert_eq!(std::mem::size_of::<PropMap>(), 32);
        assert_eq!(std::mem::size_of::<ObjData>(), 64);
    }
}
