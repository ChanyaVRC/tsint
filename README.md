# tsint

[![crates.io](https://img.shields.io/crates/v/tsint.svg)](https://crates.io/crates/tsint)
[![API Docs](https://img.shields.io/badge/docs-GitHub%20Pages-blue)](https://chanyavrc.github.io/tsint/)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

外部クレート依存ゼロ（`std` のみ）・`#![forbid(unsafe_code)]` の純 Rust 製 TypeScript インタプリタです。
ノベルゲームエンジン **[Noiria](https://github.com/ChanyaVRC/noiria)** のデフォルト配布（`dist`）スクリプトエンジンとして利用されており、単体の埋め込みクレートとしても使えます。

- **リポジトリ**: https://github.com/ChanyaVRC/tsint
- **crates.io**: https://crates.io/crates/tsint
- **API ドキュメント（rustdoc）**: https://chanyavrc.github.io/tsint/ （[docs.rs](https://docs.rs/tsint)）
- **Noiria エコシステム**: [Noiria エンジン](https://github.com/ChanyaVRC/noiria) / [Noiria Wiki & Website](https://chanyavrc.github.io/noiria-site/)

## 特徴

- **ゼロ依存・純安全 Rust**: `Cargo.toml` の `[dependencies]`・`dev-dependencies` は空で、`std` のみで完結します。クレート本体は `#![forbid(unsafe_code)]` です。
- **明示スタックのバイトコード VM**: AST を関数単位の線形バイトコードへコンパイルし、ヒープ上のフレームスタック（`Vm::frames`）で実行します。非キャプチャローカル変数の非ボックス化、小オブジェクト高速パス＋遅延 O(1) 索引の `PropMap`、循環参照 GC を備えています。
- **Promise / `async`・`await` / ホスト駆動イベントループ**: `await` 時にタスクのフレーム列を中断・保存し、`HostPromise` と `run_event_loop()` でゲームループ等のホスト側からマイクロタスクを駆動できます。
- **内蔵正規表現エンジン**: 明示バックトラックスタックとアンドゥログ（`trail`）による反復実行器を内蔵し、ステップ数・深さ上限で壊滅的バックトラック（ReDoS）を防止します。
- **ES モジュール解決**: `ModuleHost` トレイトを実装することで、複数モジュール間の `import`/`export` およびエントリモジュールのトップレベル `await` に対応します。
- **決定的な実行と安全上限**: 現在時刻（`set_now_fn`）と乱数源（`set_random_fn`）をホストから注入でき、未設定時は決定的に動作します。パーサ/コンパイラ/VM の再帰深度や配列・文字列サイズにも上限を設けています。

## クイックスタート

### インストール

```sh
cargo add tsint
```

または `Cargo.toml` に追加します。

```toml
[dependencies]
tsint = "0.2.0"
```

### 基本的な実行とホスト関数登録

```rust
use std::rc::Rc;
use tsint::value::Value;
use tsint::Interpreter;

fn main() -> Result<(), tsint::InterpError> {
    let mut interp = Interpreter::new();
    interp.register_native(
        "addOne",
        1,
        Rc::new(|_vm, _this, args| {
            let n = match args.first() {
                Some(Value::Number(n)) => *n,
                _ => 0.0,
            };
            Ok(Value::Number(n + 1.0))
        }),
    );

    let source = r#"
        const x: number = addOne(41);
        export const answer = x;
    "#;
    let exports = interp.run_module(source, "main.ts")?;
    assert_eq!(exports.len(), 1);
    Ok(())
}
```

### 非同期 API とイベントループ

```rust
use std::cell::RefCell;
use std::rc::Rc;
use tsint::value::Value;
use tsint::vm::{HostPromise, PumpState};
use tsint::Interpreter;

fn main() -> Result<(), tsint::InterpError> {
    let mut interp = Interpreter::new();
    let pending: Rc<RefCell<Option<HostPromise>>> = Rc::new(RefCell::new(None));
    let pending_for_fn = pending.clone();

    interp.register_native_async("waitTick", 0, move |_vm, _this, _args, handle| {
        *pending_for_fn.borrow_mut() = Some(handle);
    });

    interp.run_module("async function job() { await waitTick(); } job();", "main.ts")?;
    assert_eq!(interp.run_event_loop(), PumpState::Waiting);

    if let Some(handle) = pending.borrow_mut().take() {
        handle.resolve(interp.vm(), Value::Undefined);
    }
    assert_eq!(interp.run_event_loop(), PumpState::Idle);
    Ok(())
}
```

### 複数モジュールの実行（`ModuleHost`）

```rust
use tsint::module::{ModuleError, ModuleHost, ModuleOutcome};
use tsint::Interpreter;

struct InMemoryHost;

impl ModuleHost for InMemoryHost {
    fn resolve(&self, specifier: &str, _referrer: &str) -> Result<String, String> {
        Ok(specifier.to_string())
    }
    fn load(&self, resolved: &str) -> Result<String, String> {
        match resolved {
            "entry.ts" => Ok("import { v } from 'dep.ts'; export const out = v * 2;".into()),
            "dep.ts" => Ok("export const v: number = 21;".into()),
            _ => Err(format!("not found: {resolved}")),
        }
    }
}

fn main() -> Result<(), ModuleError> {
    let mut interp = Interpreter::new();
    match interp.run_module_graph("entry.ts", &InMemoryHost)? {
        ModuleOutcome::Settled(exports) => {
            assert_eq!(exports.len(), 1);
        }
        ModuleOutcome::Pending => {
            // トップレベル await が HostPromise 待ち。
            // HostPromise を解決しつつ interp.run_event_loop() で駆動する。
        }
    }
    Ok(())
}
```

### その他の主なホスト API

| API | 用途 |
| --- | --- |
| `tsint::parse_module(source, name)` | ソースをパースして `ast::Module` を取得（`count_statements` / `count_functions` 等の統計ヘルパー付き） |
| `Interpreter::define_global(name, value)` | 任意の `Value` をグローバル変数として定義 |
| `Interpreter::set_console_hook(f)` | `console.{log,warn,error,info}` の出力先を差し替え（既定は標準出力） |
| `Interpreter::set_now_fn(f)` | `Date` が参照する現在時刻（ミリ秒）を注入（未設定時は常に `0`） |
| `Interpreter::set_random_fn(f)` | `Math.random()` の乱数源を注入（未設定時は固定シードの決定的 PRNG） |
| `Interpreter::set_unhandled_rejection_hook(f)` | 未捕捉 Promise reject の通知フックを設定 |
| `Interpreter::collect_garbage()` / `vm.set_gc_threshold(n)` | 循環参照 GC の明示実行および自動起動閾値の設定 |

### テスト・ベンチマーク実行

```sh
cargo test
cargo bench --bench perf
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo doc --no-deps
```

`tests/` 内のコーパス統合テスト（`corpus.rs`, `vm_corpus.rs`, `kag_full.rs`）は隣接ディレクトリに `../noiria` がある場合に実コーパスで実行され、無い環境では自動でスキップされます（`fuzz.rs` は内蔵の合成ソースへフォールバックします）。

## 対応機能と仕様

### 言語構文

| カテゴリ | 対応内容 |
| --- | --- |
| 宣言 | `const` / `let` / `var`、関数宣言・関数式・アロー関数（`async`・デフォルト引数・rest 引数対応）、`class`（メソッド・getter/setter・`static`・private `#field`・コンストラクタ・フィールド初期化子） |
| 制御構文 | `if`/`else`、`while`、`do...while`、`for` / `for...of` / `for...in` / `for await...of`、`switch`/`case`/`default`、`try`/`catch`（バインディング省略可）/`finally`、`throw`、`return`、ラベル付き `break`/`continue` |
| 式・演算子 | テンプレートリテラル（`${}` ネスト可）、分割代入（オブジェクト/配列・ネスト・デフォルト・rest）、スプレッド、オプショナルチェーン `?.`、`??` / `??=`、三項・論理・ビット・比較・べき乗 `**`、`typeof`/`instanceof`/`in`/`delete`/`void`、`new`、`async`/`await`（トップレベル `await` 含む）、正規表現リテラル、オブジェクトリテラル（ショートハンド・メソッド・getter/setter・computed key・spread） |
| TypeScript 構文 | 型注釈・ジェネリクス・`interface`・`type` エイリアス・`declare module`/`declare namespace`・修飾子（`public`/`private`/`protected`/`readonly`/`abstract`/`override`）・`as`/`satisfies`/非 null アサーション `!` をパース時に読み飛ばして実行（型チェックは行わない） |
| モジュール | `import`（default / named / rename / `* as ns` / side-effect / `import type`）、`export`（named / rename / re-export `from` / `export * from` / `export * as ns from` / `export default` / `export type`） |

### 組み込みオブジェクト・グローバル

| 種類 | 対応メンバー |
| --- | --- |
| `console` | `log`, `warn`, `error`, `info` |
| `Object` | `Object()`, `keys`, `values`, `entries`, `assign` |
| `Array` | `Array()`, `isArray`, `push`, `pop`, `shift`, `unshift`, `slice`, `splice`, `join`, `indexOf`, `includes`, `concat`, `map`, `filter`, `forEach`, `find`, `flatMap`, `some`, `every` |
| `String` | `String()`, `slice`, `split`, `trim`, `startsWith`, `endsWith`, `includes`, `indexOf`, `replace`, `replaceAll`, `match`, `search`, `toLowerCase`, `toUpperCase`, `charCodeAt`, `codePointAt`, `repeat`, `padStart`, `padEnd` |
| `Number` / グローバル | `Number()`, `Number.isFinite`, `Number.NaN`, `POSITIVE_INFINITY`, `NEGATIVE_INFINITY`, `Boolean()`, `parseInt`, `parseFloat`, `isNaN`, `NaN`, `Infinity`, `undefined`, `globalThis` |
| `Math` | `floor`, `ceil`, `round`, `abs`, `min`, `max`, `pow`, `random`, `PI` |
| `JSON` | `parse`, `stringify` |
| `Map` / `Set` | `Map`: `get`, `set`, `has`, `delete`, `keys`, `values`, `entries`, `forEach`, `clear`, `size` / `Set`: `add`, `has`, `delete`, `keys`, `values`, `forEach`, `clear`, `size` |
| `Date` | `new Date(ms?)`, `getTime`, `toLocaleString`, `toString` |
| `Promise` | `new Promise`, `resolve`, `reject`, `all`, `race`, `then`, `catch`, `finally` |
| `RegExp` | `new RegExp`, `test`, `exec`, `toString`, `lastIndex`, `source`, `flags`, `global`, `ignoreCase`, `multiline`, `dotAll`, `unicode` |
| `Function` / `Error` | `new Function(...)`、`Error` / `TypeError` / `RangeError` / `SyntaxError` / `ReferenceError`（`instanceof` 判定対応） |

### 正規表現エンジン

| 項目 | 仕様 |
| --- | --- |
| 対応構文 | リテラル・`.`、文字クラス `[...]` / `[^...]` / 範囲、`\d\D\w\W\s\S`、制御・16 進・Unicode エスケープ（`\n\r\t\v\f\0\xHH\uHHHH\u{H...}`）、量指定子 `* + ? {n} {n,} {n,m}`（非貪欲 `?` 含む）、グループ `(...)` / `(?:...)`、選択 `\|`、アンカー `^ $`、単語境界 `\b \B`、後方参照 `\1`〜、先読み `(?=...)` / `(?!...)` |
| 対応フラグ | `g`, `i`, `m`, `s`, `u`（`u` はコードポイント単位が既定のため受理のみ） |
| 実行方式・安全上限 | フラットな命令列を明示バックトラックスタック＋アンドゥログ（`trail`）で反復実行。既定の実行ステップ上限 `2,000,000`（入力長に応じて自動拡張）、バックトラック深さ上限 `50,000`、先読みネスト深さ上限 `256` を超えると `RangeError` を送出 |

### モジュール解決・非同期実行・メモリ管理

- **モジュール評価**: `run_module_graph` は `import`/`export ... from`/`export *` を AST レベルで名前空間オブジェクト参照へ書き換えてコンパイルします。解決済み specifier ごとに 1 回のみ評価・キャッシュし、`import type` / `export type ... from` は無視します。単一ファイル実行の `run_module` は `import` を含むソースをコンパイルエラーとします。
- **マイクロタスクと `await`**: `.then`/`.catch`/`.finally`、thenable 解決、`await` の再開はすべて単一の FIFO マイクロタスクキューで処理されます。`run_module` は実行後にマイクロタスクを汲み尽くして戻り、ホスト `HostPromise` 待ちが残った場合はエラーになります。ホスト駆動の継続実行には `run_module_graph` と `run_event_loop` を使用します。
- **値表現と最適化**: `PropMap` は 16 エントリ以下を線形配列の高速パスで処理し、超過時に遅延 `HashMap` 索引（トゥームストーン圧縮付き）へ切り替えます。ローカル変数はクロージャに捕捉されるスロットのみ `Boxed`（`Rc<RefCell<Value>>`）とし、非キャプチャ変数は `Direct(Value)` のまま扱います。
- **循環参照 GC**: 非循環オブジェクトは `Rc` で即時解放され、循環参照は弱参照レジストリと 5 フェーズのマーク＋外部参照カウント検査（trial-deletion）で回収します。通常はセーフポイント（新規オブジェクト数が閾値到達時、最小 `2048`）で自動実行され、ホスト側が保持する `Value` や `HostPromise` は保護されます。深いオブジェクトグラフの解放には反復 `Drop` を用います。

## 制約・非対応範囲

`tsint` は汎用 ECMAScript エンジンではなく実用サブセットを対象としており、以下の仕様は非対応または簡易挙動となっています。

### 言語構文・型

- **非対応構文**: ジェネレータ（`function*` / `yield`）、`enum`、デコレータ（`@decorator`）、`class` の `extends` / `super`、タグ付きテンプレートリテラル（`` tag`...` ``）、`Symbol`。
- **型情報**: TypeScript の型チェックは行いません。型注釈や `interface`/`type` 宣言は実行時に捨てられます。

### ランタイム・組み込みセマンティクス

- **等価演算と配列**: `==` は主要規則（`null == undefined`、数値・文字列・真偽値変換、オブジェクトの `ToPrimitive`）のみ実装しています。配列の穴（`[1, , 3]`）は `undefined` として扱います。
- **`console` / `Date`**: `console.log` は簡易文字列化を行います。`Date.prototype.toLocaleString` は UTC 固定の `YYYY-MM-DD HH:MM:SS` 形式であり、`set_now_fn` 未設定時の現在時刻は常に `0` です。
- **Promise / 非同期**:
  - `Promise.any` / `Promise.allSettled` / `AggregateError` は非対応です。
  - `Promise.prototype.finally` はコールバックが同期的に完了する前提です（返り値の Promise 待機は行わず、例外送出時のみ結果を上書きします）。
  - `for await...of` は非同期イテレータプロトコル（`Symbol.asyncIterator`）に非対応で、通常の `for...of` と同様に値を配列へ実体化して反復します。
  - `await` の再開は常に 1 マイクロタスク遅延で固定です。
  - ネイティブ関数から Rust の再帰経由で呼ばれる同期コールバック（`Array.prototype.forEach`、getter/setter 等）の内側で直接 `await` すると中断できず `TypeError` になります（`async` 関数呼び出しとして独立したタスクを起動した場合は中断できます）。
  - `setTimeout` / `queueMicrotask` 等のグローバル非同期 API は組み込まれていません。必要な API はホスト側から `register_native_async` で注入します。
- **モジュール**:
  - 循環 `import` では、評価完了前に参照されたプロパティが `undefined` になります。named import はモジュール評価完了時の値スナップショットであり、`export let` 再代入のライブバインディングには非対応です。
  - 依存モジュール（エントリ以外）のトップレベル `await` が未解決のホスト Promise 待ちで残ると `ModuleError::Runtime` になります（`ModuleOutcome::Pending` を許すのはエントリモジュールのみです）。

### 正規表現

- **非対応構文・フラグ**: 後読み（`(?<=...)` / `(?<!...)`）、名前付きキャプチャ（`(?<name>...)` / `\k<name>`）、`y`（sticky）・`d`（indices）フラグ、Unicode プロパティエスケープ（`\p{...}`）はコンパイルエラーになります。
- **文字単位・文字クラス**: `u` フラグの有無に関わらず Rust の `char`（Unicode コードポイント）単位で動作します（UTF-16 サロゲートペアを 2 文字として扱いません）。`\s` は `char::is_whitespace()` + BOM（`U+FEFF`）による近似、`i` フラグは `to_lowercase()` 先頭文字同士の簡易比較です。
- **`lastIndex` の扱い**: `String.prototype.{replace,replaceAll,split,search}` および `g` フラグ無しの `match` は、渡された `RegExp` オブジェクトの `lastIndex` を更新しません（`exec` / `test` / `g` 付き `match` の典型パターンではステートフルに動作します）。

## モジュール構成

```text
src/
  lib.rs              公開 API（parse_module, Interpreter, InterpError）
  lexer.rs            レキサ（/ の曖昧性解決、ネストテンプレート、ASI 改行フラグ）
  ast.rs              AST 定義（NodeId・Span・統計ヘルパー）
  parser.rs           パーサ本体・エントリポイント
  parser/
    expr.rs           式の Pratt / 優先順位パース
    stmt.rs           文・制御構造・class・import/export・declare のパース
    pattern.rs        分割代入パターン
    types.rs          TS 型注釈・interface・generics の読み飛ばし
  bytecode.rs         バイトコード命令セット（OpCode）・Chunk・例外テーブル
  compiler/
    mod.rs            コンパイラ本体・スコープ・クロージャ捕捉解析
    stmt.rs           文・巻き上げ・制御フロー・try/catch/finally 展開
    pattern.rs        分割代入・関数・クラスのコンパイル
    expr.rs           式・演算子・代入・オプショナルチェーンのコンパイル
  value.rs            ランタイム値（Value, ObjData, PropMap, PromiseData 等）
  vm/
    mod.rs            VM 本体・フレーム・安全上限・HostPromise・PumpState
    dispatch.rs       バイトコード実行ループ・例外巻き戻し
    call.rs           関数/メソッド呼び出し・new・クロージャ/クラス生成
    props.rs          プロパティ/添字アクセス・instanceof・イテレータ実体化
    async_rt.rs       Promise 解決・マイクロタスクキュー・await 中断/再開・イベントループ
    gc.rs             マーク＋trial-deletion 循環参照 GC
    ops.rs            JS 型変換・算術/比較/等価演算
  builtins/
    mod.rs            組み込みメソッドディスパッチ共通基盤
    globals.rs        console / Object / Math / Number / Date / Error / Function 等
    array.rs          Array.prototype メソッド
    string.rs         String.prototype メソッド
    collections.rs    Map / Set コンストラクタとメソッド
    json.rs           JSON.parse / JSON.stringify
    promise.rs        Promise コンストラクタ・静的/プロトタイプメソッド
    regex.rs          RegExp および文字列正規表現操作
  regex/
    mod.rs            正規表現エンジン公開 API・フラグ処理
    charclass.rs      文字クラスと ASCII ビットマップ
    parser.rs         正規表現パーサ・AST
    compiler.rs       正規表現命令列コンパイラ
    engine.rs         明示バックトラックスタック＋アンドゥログ実行器
  module.rs           ES モジュールシステム（ModuleHost, run_module_graph）
  hash.rs             内部テーブル用のゼロ依存ハッシャー（FxHash）
benches/
  perf.rs             ゼロ依存の性能・アロケーションベンチマークスイート
tests/                構文・VM・非同期・正規表現・モジュール・ファズ・コーパス統合テスト
```

## ライセンス

[MIT License](LICENSE)
