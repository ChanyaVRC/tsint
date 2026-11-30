//! tsint — 完全自作・ゼロ依存（`std` のみ）・`#![forbid(unsafe_code)]` の TypeScript インタプリタ。
//!
//! ノベルゲームエンジン [Noiria](https://github.com/ChanyaVRC/noiria) の
//! デフォルト配布スクリプトエンジンとして設計・実装されており、単体の埋め込みクレートとしても利用できる。
//!
//! ## 主な機能
//!
//! - レキサ + パーサ（[`parse_module`]）
//! - バイトコードコンパイラ + 明示スタック VM（非キャプチャローカル変数の非ボックス化・
//!   小オブジェクト高速パス＋遅延 O(1) `PropMap` 索引・マーク＋trial-deletion 循環参照 GC）
//! - Promise / `async`・`await` / ホスト駆動イベントループ（[`Interpreter::register_native_async`]・
//!   [`Interpreter::run_event_loop`]）
//! - 明示バックトラックスタック＋アンドゥログ方式の内蔵正規表現エンジン（[`regex`]）
//! - ES モジュールシステム（[`module::ModuleHost`]・[`Interpreter::run_module_graph`]）
//!
//! ## クイックスタート
//!
//! ```rust
//! use std::rc::Rc;
//! use tsint::value::Value;
//! use tsint::Interpreter;
//!
//! let mut interp = Interpreter::new();
//! interp.register_native(
//!     "addOne",
//!     1,
//!     Rc::new(|_vm, _this, args| {
//!         let n = match args.first() {
//!             Some(Value::Number(n)) => *n,
//!             _ => 0.0,
//!         };
//!         Ok(Value::Number(n + 1.0))
//!     }),
//! );
//!
//! let exports = interp
//!     .run_module("const x: number = addOne(41); export const answer = x;", "main.ts")
//!     .unwrap();
//! assert_eq!(exports.len(), 1);
//! assert!(matches!(exports[0].1, Value::Number(42.0)));
//! ```
//!
//! 対応構文や制約の詳細については `README.md` を参照。

#![forbid(unsafe_code)]

pub mod ast;
pub mod builtins;
pub mod bytecode;
pub mod compiler;
pub(crate) mod hash;
pub mod lexer;
pub mod module;
pub mod parser;
pub mod regex;
pub mod value;
pub mod vm;

pub use ast::Module;
pub use parser::ParseError;

use std::rc::Rc;

/// ソース文字列を 1 モジュールとしてパースする。
///
/// `name` は診断メッセージや `Module::name` に使われる識別子（多くはファイルパス）。
pub fn parse_module(source: &str, name: &str) -> Result<Module, ParseError> {
    let parser = parser::Parser::new(source)?;
    parser.parse_module(name)
}

/// `run_module` の失敗要因。
#[derive(Debug)]
pub enum InterpError {
    Parse(ParseError),
    Compile(compiler::CompileError),
    /// 未捕捉の例外（表示用に文字列化済み）。
    Runtime(String),
}

impl std::fmt::Display for InterpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InterpError::Parse(e) => write!(f, "{e}"),
            InterpError::Compile(e) => write!(f, "{e}"),
            InterpError::Runtime(s) => write!(f, "未捕捉の例外: {s}"),
        }
    }
}

impl std::error::Error for InterpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            InterpError::Parse(e) => Some(e),
            InterpError::Compile(e) => Some(e),
            InterpError::Runtime(_) => None,
        }
    }
}

impl From<ParseError> for InterpError {
    fn from(e: ParseError) -> Self {
        InterpError::Parse(e)
    }
}

impl From<compiler::CompileError> for InterpError {
    fn from(e: compiler::CompileError) -> Self {
        InterpError::Compile(e)
    }
}

/// `tsint` の公開エントリポイント。`Interpreter::new()` → `register_native` /
/// `register_native_async` → `run_module` / `run_module_graph` の順で使う。
pub struct Interpreter {
    vm: vm::Vm,
}

impl Interpreter {
    /// 組み込みオブジェクト一式を備えた新しいインタプリタを生成する。
    pub fn new() -> Self {
        Interpreter { vm: vm::Vm::new() }
    }

    /// ホスト関数をグローバルとして登録する（`Noiria` の `sys.*` 等に相当）。
    pub fn register_native(&mut self, name: &str, arity: usize, f: value::NativeFn) {
        self.vm.register_native(name, arity, f);
    }

    /// 任意のグローバル値を直接登録する。
    pub fn define_global(&mut self, name: &str, value: value::Value) {
        self.vm.define_global(name, value);
    }

    /// `console.log` 相当の出力フックを差し替える（既定は標準出力）。
    pub fn set_console_hook(&mut self, f: impl FnMut(&str) + 'static) {
        self.vm.on_log = Box::new(f);
    }

    /// `Date` 等が使う「現在時刻」をホストから注入する。VM 自体は
    /// 決定的に保つ方針（未設定なら常に 0 を返す）。
    pub fn set_now_fn(&mut self, f: impl Fn() -> f64 + 'static) {
        self.vm.now_fn = Some(Rc::new(f));
    }

    /// `Math.random()` が使う乱数生成器をホストから注入する。
    /// 未設定時は固定シードの決定的 PRNG が `[0.0, 1.0)` の値を返す。
    pub fn set_random_fn(&mut self, f: impl FnMut() -> f64 + 'static) {
        self.vm.random_fn = Some(Box::new(f));
    }

    /// 未捕捉の Promise reject をホストへ報告するフックを差し替える
    /// （既定では `on_log` へ出力する）。`Vm::run_event_loop` がマイクロタスクを
    /// 汲み尽くした時点でまだ誰も観測していない reject に対して呼ばれる。
    pub fn set_unhandled_rejection_hook(&mut self, f: impl FnMut(&value::Value) + 'static) {
        self.vm.set_unhandled_rejection_hook(f);
    }

    /// ホスト側が非同期に解決する `Promise` を返すネイティブ関数を登録する
    /// （Noiria の `op_wait` / `op_input_next_event` のようなホスト非同期 API 向け）。
    ///
    /// `f` は呼び出しの度に `HostPromise` ハンドルを受け取る。呼び出し自体は
    /// 即座にその Promise を返す（同期）。ハンドルはホスト側で保持しておき、
    /// 後で（タイマー発火・入力イベント等のタイミングで）
    /// `HostPromise::resolve`/`reject` を呼んで解決する。
    pub fn register_native_async(
        &mut self,
        name: &str,
        arity: usize,
        f: impl Fn(&mut vm::Vm, value::Value, &[value::Value], vm::HostPromise) + 'static,
    ) {
        let f = Rc::new(f);
        self.vm.register_native(
            name,
            arity,
            Rc::new(move |vm, this, args| {
                let (promise_val, handle) = vm.new_host_promise();
                f(vm, this, args, handle);
                Ok(promise_val)
            }),
        );
    }

    /// マイクロタスクキューを汲み尽くす（`.then` 反応・`await` の再開等）。
    /// 保留中のホスト Promise（`register_native_async` 由来）がまだ残って
    /// いれば `PumpState::Waiting`、無ければ `PumpState::Idle` を返す。
    /// ゲームループの 1 フレームごとにこれを呼び、ホスト Promise を解決して
    /// からまた呼ぶ形で駆動する。
    pub fn run_event_loop(&mut self) -> vm::PumpState {
        self.vm.run_event_loop()
    }

    /// 内部の [`vm::Vm`] への可変参照を返す。
    pub fn vm(&mut self) -> &mut vm::Vm {
        &mut self.vm
    }

    /// 到達不能な循環参照を明示的に回収し、解放（参照切断）したオブジェクト数を返す。
    pub fn collect_garbage(&mut self) -> usize {
        self.vm.collect_garbage()
    }

    /// ソースをパース・コンパイル・実行し、export された値の一覧を返す。
    /// `import` 文を含むモジュールは明確なエラーになる（複数モジュールには
    /// [`Interpreter::run_module_graph`] を使用する）。
    pub fn run_module(
        &mut self,
        source: &str,
        name: &str,
    ) -> Result<Vec<(Rc<str>, value::Value)>, InterpError> {
        let module = parse_module(source, name)?;
        let chunk = compiler::compile_module(&module)?;
        self.vm
            .run_module(chunk)
            .map_err(|thrown| InterpError::Runtime(self.vm.to_display_string(&thrown)))
    }
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new()
    }
}
