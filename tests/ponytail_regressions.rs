//! `/ponytail-audit` 指摘事項（#1〜#15）の回帰テスト。

mod vm_common;

use std::assert_matches;
use std::collections::HashMap;

use tsint::module::{ModuleHost, ModuleOutcome};
use tsint::value::Value;
use tsint::{InterpError, Interpreter, parse_module};
use vm_common::{as_bool, as_num, as_str, export, run_ok};

fn mod_str(src: &str, name: &str) -> String {
    as_str(&export(&run_ok(src), name)).to_string()
}

fn mod_bool(src: &str, name: &str) -> bool {
    as_bool(&export(&run_ok(src), name))
}

fn mod_num(src: &str, name: &str) -> f64 {
    as_num(&export(&run_ok(src), name))
}

struct MapHost(HashMap<&'static str, &'static str>);

impl ModuleHost for MapHost {
    fn resolve(&self, specifier: &str, _referrer: &str) -> Result<String, String> {
        Ok(specifier.to_string())
    }

    fn load(&self, resolved: &str) -> Result<String, String> {
        self.0
            .get(resolved)
            .map(|s| (*s).to_string())
            .ok_or_else(|| format!("not found: {resolved}"))
    }
}

fn settle(out: ModuleOutcome) -> Vec<(std::rc::Rc<str>, Value)> {
    match out {
        ModuleOutcome::Settled(e) => e,
        ModuleOutcome::Pending => panic!("unexpected Pending"),
    }
}

// =====================================================================
// #1: 比較式 `a < b(c)` と `a < b >> 1` の投機的パース状態復元
// =====================================================================

#[test]
fn p1_lt_comparison_before_call_and_shift_speculate_restore() {
    let src = r#"
        function getLen(): number { return 4; }
        let sum = 0;
        for (let i = 0; i < getLen(); i++) {
            sum += i;
        }
        const cond = 3 < Math.min(5, 10);
        const a = 1;
        const b = 8;
        const shifted = a < b >> 1;
        const ushifted = a < b >>> 1;
        const parenShifted = a < b >> (1);
        const parenUshifted = a < b >>> (1);
        const geParen = a < b >= (0);
        class Dummy {}
        const newShift = new Dummy < b >> (1);
        const xs: Array<number> = [10, 20];
        function id<T>(v: T): T { return v; }
        const nestedGen = id<Array<number>>([1, 2, 3]).length;
        export const out = `${sum}|${cond}|${shifted}|${ushifted}|${parenShifted}|${parenUshifted}|${geParen}|${newShift}|${xs.length}|${id<number>(42)}|${nestedGen}`;
    "#;
    assert_eq!(
        mod_str(src, "out"),
        "6|true|true|true|true|true|true|false|2|42|3"
    );
}

// =====================================================================
// #2: オプショナルチェーンを含む連続関数呼び出しのスタック整合性
// =====================================================================

#[test]
fn p2_optional_chain_chained_calls_preserve_stack() {
    let src = r#"
        function f(x: number, y: any): string {
            return `${x}:${y}`;
        }
        const a: any = null;
        const b: any = { m() { return () => 99; } };
        const fnNull: any = null;
        const fnOk: any = () => () => 77;
        const r1 = f(1, a?.m()());
        const r2 = f(2, b?.m()());
        const r3 = f(3, fnNull?.()());
        const r4 = f(4, fnOk?.()());
        const b2: any = { m() { return null; } };
        const r5 = f(5, b2?.m()?.());
        let acc = 0;
        for (let i = 0; i < 500; i++) {
            a?.m()();
            fnNull?.()();
            acc += 1;
        }
        export const out = `${r1}|${r2}|${r3}|${r4}|${r5}|${acc}`;
    "#;
    assert_eq!(
        mod_str(src, "out"),
        "1:undefined|2:99|3:undefined|4:77|5:undefined|500"
    );
}

// =====================================================================
// #3: finally 無し内側 try/catch 脱出時の外側 finally 例外誤捕捉防止
// =====================================================================

#[test]
fn p3_inner_try_catch_without_finally_does_not_catch_outer_finally_throw() {
    let src = r#"
        function testReturn(): string {
            try {
                try {
                    return "ok";
                } catch (e) {
                    return "wrong-inner-catch";
                }
            } finally {
                throw "outer-return";
            }
        }
        function testBreak(): string {
            for (let i = 0; i < 1; i++) {
                try {
                    try {
                        break;
                    } catch (e) {
                        return "wrong-break-catch";
                    }
                } finally {
                    throw "outer-break";
                }
            }
            return "unreachable";
        }
        function testContinue(): string {
            for (let i = 0; i < 1; i++) {
                try {
                    try {
                        continue;
                    } catch (e) {
                        return "wrong-continue-catch";
                    }
                } finally {
                    throw "outer-continue";
                }
            }
            return "unreachable";
        }
        function testNormalInnerCatch(): string {
            try {
                try {
                    throw "inner";
                } catch (e) {
                    return `caught:${e}`;
                }
            } finally {
                // 例外なし
            }
        }
        function catchStr(fn: () => string): string {
            try { return fn(); } catch (e) { return `thrown:${e}`; }
        }
        export const out = [
            catchStr(testReturn),
            catchStr(testBreak),
            catchStr(testContinue),
            catchStr(testNormalInnerCatch),
        ].join("|");
    "#;
    assert_eq!(
        mod_str(src, "out"),
        "thrown:outer-return|thrown:outer-break|thrown:outer-continue|caught:inner"
    );
}

// =====================================================================
// #4: パーサ再帰深さ上限ガード（全 8 経路）
// =====================================================================

#[test]
fn p4_parser_depth_limit_guards_all_recursive_entries() {
    let depth = 2000usize;
    let cases = [
        // 1. parse_args
        format!("{}1{};", "f(".repeat(depth), ")".repeat(depth)),
        // 2. `[` indexing
        format!("a{}0{};", "[a".repeat(depth), "]".repeat(depth)),
        // 3. template literal
        format!("{}1{};", "`${".repeat(depth), "}`".repeat(depth)),
        // 4. new
        format!("{}F;", "new ".repeat(depth)),
        // 5. arrow body
        format!("{}1;", "x => ".repeat(depth)),
        // 6. right-associative **
        format!("{}1;", "1 ** ".repeat(depth)),
        // 7. destructuring pattern (array & object)
        format!("const {}x{} = 0;", "[".repeat(depth), "]".repeat(depth)),
        format!(
            "const {}x{} = 0;",
            "{ a: ".repeat(depth),
            " }".repeat(depth)
        ),
        // 8. skip_type
        format!(
            "type T = {}number{};",
            "A<".repeat(depth),
            ">".repeat(depth)
        ),
        // 9. function expression default param
        format!(
            "const f = {}0{};",
            "function(a=".repeat(depth),
            "){}".repeat(depth)
        ),
        // 10. class expression extends & field initializer
        format!("const c = {}A {{}};", "class extends ".repeat(depth)),
        format!(
            "const c = {}0{};",
            "class { x = ".repeat(depth),
            " }".repeat(depth)
        ),
    ];
    for (i, src) in cases.iter().enumerate() {
        let res = parse_module(src, &format!("depth_case_{i}.ts"));
        assert!(res.is_err(), "case {i} should fail with ParseError");
    }
}

// =====================================================================
// #5: 宣言なし `for (k in obj)` と `allow_in` 復元
// =====================================================================

#[test]
fn p5_for_in_without_declaration_and_allow_in_restore() {
    let src = r#"
        let k: string;
        const keys: string[] = [];
        for (k in { a: 1, b: 2, c: 3 }) {
            keys.push(k);
        }
        const holder: any = {};
        const keys2: string[] = [];
        for (holder.prop in { x: 10, y: 20 }) {
            keys2.push(holder.prop);
        }
        // 括弧内・添字内・関数本体内では `in` 演算子が使える
        const obj = { p: 1 };
        let parenOk = false;
        for (let i = ("p" in obj) ? 0 : 1; i < 1; i++) {
            parenOk = true;
        }
        const slots: any[] = [{}];
        const keys3: string[] = [];
        for (slots["p" in obj ? 0 : 1].k in { z: 1 }) {
            keys3.push(slots[0].k);
        }
        let fnInOk = false;
        for ((function() { return "p" in obj; })(); !fnInOk; ) {
            fnInOk = true;
        }
        let clsOut: any;
        for (clsOut = class { x = "p" in obj; }; false; ) {}
        const clsFieldOk = new clsOut().x === true;
        export const out = `${keys.join(",")}|${keys2.join(",")}|${keys3.join(",")}|${parenOk}|${fnInOk}|${clsFieldOk}`;
    "#;
    assert_eq!(mod_str(src, "out"), "a,b,c|x,y|z|true|true|true");
    // 宣言なし for init 内のクラス式計算プロパティキーでも `in` がパースできること
    assert!(
        parse_module(
            r#"const obj = { p: 1 }; let c; for (c = class { ["p" in obj ? "a" : "b"] = 1; }; false; ) {}"#,
            "for_init_class_computed_in.ts"
        )
        .is_ok()
    );
}

// =====================================================================
// #6: `String.prototype.charCodeAt` / `codePointAt` の負数・非有限数添字
// =====================================================================

#[test]
fn p6_string_char_code_at_and_code_point_at_negative_and_non_finite() {
    let src = r#"
        const s = "abc";
        const isStrictlyNaN = (v: any) => typeof v === "number" && v !== v;
        export const ok = [
            isStrictlyNaN(s.charCodeAt(-1)),
            isStrictlyNaN(s.charCodeAt(-100)),
            isStrictlyNaN(s.charCodeAt(Infinity)),
            isStrictlyNaN(s.charCodeAt(-Infinity)),
            s.charCodeAt(NaN) === 97,
            s.charCodeAt() === 97,
            s.charCodeAt(-0.5) === 97,
            s.charCodeAt(1) === 98,
            s.codePointAt(-1) === undefined,
            s.codePointAt(-100) === undefined,
            s.codePointAt(Infinity) === undefined,
            s.codePointAt(-Infinity) === undefined,
            s.codePointAt(NaN) === 97,
            s.codePointAt() === 97,
            s.codePointAt(-0.5) === 97,
            s.codePointAt(2) === 99,
        ].every(Boolean);
    "#;
    assert!(mod_bool(src, "ok"));
}

// =====================================================================
// #7: `Array.prototype.splice` 第 2 引数の仕様準拠変換
// =====================================================================

#[test]
fn p7_array_splice_delete_count_coercion() {
    let src = r#"
        const a0 = [1, 2, 3];
        const r0 = a0.splice();

        const a1 = [1, 2, 3, 4];
        const r1 = a1.splice(1, "2" as any);

        const a2 = [1, 2, 3, 4];
        const r2 = a2.splice(1, undefined as any);

        const a3 = [1, 2, 3, 4];
        const r3 = a3.splice(1);

        const a4 = [1, 2, 3, 4];
        const r4 = a4.splice(1, "abc" as any, 99);

        const a5 = [1, 2, 3, 4];
        const r5 = a5.splice(1, true as any, 88);

        export const out = [
            `${r0.join(",")}/${a0.join(",")}`,
            `${r1.join(",")}/${a1.join(",")}`,
            `${r2.join(",")}/${a2.join(",")}`,
            `${r3.join(",")}/${a3.join(",")}`,
            `${r4.join(",")}/${a4.join(",")}`,
            `${r5.join(",")}/${a5.join(",")}`,
        ].join("|");
    "#;
    assert_eq!(
        mod_str(src, "out"),
        "/1,2,3|2,3/1,4|/1,2,3,4|2,3,4/1|/1,99,2,3,4|2/1,88,3,4"
    );
}

// =====================================================================
// #8: TDZ 書き込みチェック & モジュールトップレベル `return` 禁止
// =====================================================================

#[test]
fn p8_tdz_write_checks_and_top_level_return_error() {
    let tdz_cases = [
        "x = 1; let x = 2;",
        "const y = (x = 1); let x = 2;",
        "(() => { x = 1; })(); let x = 2;",
        "function f() { x = 1; let x = 2; } f();",
        "function f() { (() => { x = 1; })(); let x = 2; } f();",
    ];
    for (i, src) in tdz_cases.iter().enumerate() {
        let mut interp = Interpreter::new();
        let err = interp
            .run_module(src, &format!("tdz_write_{i}.ts"))
            .expect_err("TDZ write should fail");
        assert_matches!(err, InterpError::Runtime(msg) if msg.contains("ReferenceError"));
    }

    for src in ["return; export const x = 42;", "return 1;"] {
        let mut interp = Interpreter::new();
        let err = interp
            .run_module(src, "top_return.ts")
            .expect_err("top-level return should be compile error");
        assert_matches!(err, InterpError::Compile(_));
    }

    assert_eq!(
        mod_num("function f() { return 42; } export const r = f();", "r"),
        42.0
    );
}

// =====================================================================
// #9: `MAX_ARRAY_LEN`（スプレッド/配列拡張メソッド）と `JSON.stringify` 上限
// =====================================================================

#[test]
fn p9_array_len_and_json_stringify_size_limits() {
    let src = r#"
        function isRange(fn: () => void): boolean {
            try { fn(); return false; } catch (e) { return e instanceof RangeError; }
        }

        // concat: 1M * 17 > MAX_ARRAY_LEN (16,777,216)
        const m1 = new Array(1 << 20);
        const concatOk = isRange(() => {
            m1.concat(m1, m1, m1, m1, m1, m1, m1, m1, m1, m1, m1, m1, m1, m1, m1, m1);
        });

        // SpreadAppendArray / flatMap: 2 * (8,388,609) > MAX_ARRAY_LEN
        const halfPlusOne = new Array(8388609);
        const spreadOk = isRange(() => { return [...halfPlusOne, ...halfPlusOne]; });
        const flatMapOk = isRange(() => { [0, 1].flatMap(() => halfPlusOne); });

        // push / unshift / splice on MAX_ARRAY_LEN array
        const full = new Array(16777216);
        const pushOk = isRange(() => { full.push(1); });
        const unshiftOk = isRange(() => { full.unshift(1); });
        const spliceOk = isRange(() => { full.splice(0, 0, 1); });

        // JSON.stringify shared-DAG exceeding MAX_STRING_BYTES (64 MiB)
        const bigStr = "a".repeat(1 << 20); // 1 MiB
        let dag: any = [bigStr, bigStr];
        for (let i = 0; i < 6; i++) dag = [dag, dag]; // 128 copies = 128 MiB
        const jsonOk = isRange(() => { JSON.stringify(dag); });

        export const ok = [concatOk, spreadOk, flatMapOk, pushOk, unshiftOk, spliceOk, jsonOk].every(Boolean);
    "#;
    assert!(mod_bool(src, "ok"));
}

// =====================================================================
// #10: `parseFloat` 指数表記と `Infinity` / `+Infinity` / `-Infinity`
// =====================================================================

#[test]
fn p10_parse_float_exponents_and_infinity() {
    let src = r#"
        export const ok = [
            parseFloat("1e3") === 1000,
            parseFloat("1.5e-2") === 0.015,
            parseFloat("-2.5E+3xyz") === -2500,
            parseFloat(".5e2") === 50,
            parseFloat("1e") === 1,
            parseFloat("1e+") === 1,
            parseFloat("1e-abc") === 1,
            parseFloat("Infinity") === Infinity,
            parseFloat("+Infinity") === Infinity,
            parseFloat("-Infinity") === -Infinity,
            parseFloat("  Infinity123") === Infinity,
            isNaN(parseFloat("infinity")),
            isNaN(parseFloat("e5")),
        ].every(Boolean);
    "#;
    assert!(mod_bool(src, "ok"));
}

// =====================================================================
// #11: `Map.delete` / `Set.delete` トゥームストーン圧縮（順序・再挿入・大量削除）
// =====================================================================

#[test]
fn p11_map_set_delete_tombstone_order_reinsert_and_bulk() {
    let src = r#"
        const m = new Map<number, number>();
        const s = new Set<number>();
        const N = 3000;
        for (let i = 0; i < N; i++) {
            m.set(i, i * 10);
            s.add(i);
        }
        // 前半 2990 件を順次削除（O(1) 償却）
        for (let i = 0; i < N - 10; i++) {
            if (!m.delete(i) || !s.delete(i)) throw new Error("delete failed");
        }
        // 削除済みキーの再挿入は末尾に移動
        m.set(0, 999);
        s.add(0);
        const mk = m.keys();
        const sk = s.values();
        export const out = [
            m.size,
            s.size,
            m.get(0),
            m.get(N - 1),
            m.has(1),
            s.has(1),
            mk[0],
            mk[mk.length - 1],
            sk[0],
            sk[sk.length - 1],
        ].join("|");
    "#;
    assert_eq!(
        mod_str(src, "out"),
        "11|11|999|29990|false|false|2990|0|2990|0"
    );
}

// =====================================================================
// #12: 名前付き関数式・クラス式・`export default function f` の自己参照
// =====================================================================

#[test]
fn p12_named_fn_expr_class_expr_and_export_default_self_ref() {
    let src = r#"
        const fact = function f(n: number): number {
            return n <= 1 ? 1 : n * f(n - 1);
        };
        const outerFType = typeof f;
        const shadow = (function g(g: number) { return g; })(7);

        const Box = class C {
            val: number;
            constructor(v: number) { this.val = v; }
            static make(v: number) { return new C(v); }
            isSelf() { return this instanceof C; }
        };
        const outerCType = typeof C;
        const b = Box.make(42);

        // ループの test / update 式内の名前付き関数式・クラス式も反復ごとに独立セルを持つ
        const fnsFor: any[] = [];
        for (let i = 0; i < 2; fnsFor.push(function f() { return f; }), i++) {}
        const fnsWhile: any[] = [];
        while (fnsWhile.push(function f() { return f; }) < 2) {}
        const clssFor: any[] = [];
        for (let i = 0; i < 2; clssFor.push(class K { static self() { return K; } }), i++) {}
        const loopSelfOk =
            fnsFor[0]() === fnsFor[0] &&
            fnsFor[1]() === fnsFor[1] &&
            fnsFor[0]() !== fnsFor[1]() &&
            fnsWhile[0]() === fnsWhile[0] &&
            fnsWhile[1]() === fnsWhile[1] &&
            fnsWhile[0]() !== fnsWhile[1]() &&
            clssFor[0].self() === clssFor[0] &&
            clssFor[1].self() === clssFor[1] &&
            clssFor[0] !== clssFor[1];

        export const out = `${fact(5)}|${outerFType}|${shadow}|${b.val}|${b.isSelf()}|${outerCType}|${loopSelfOk}`;
    "#;
    assert_eq!(
        mod_str(src, "out"),
        "120|undefined|7|42|true|undefined|true"
    );

    // export default function f の自己再帰
    let host = MapHost(HashMap::from([
        (
            "fact",
            r#"
            export default function f(n: number): number {
                return n <= 1 ? 1 : n * f(n - 1);
            }
            export const internal = f(4);
            "#,
        ),
        (
            "cls",
            r#"
            export default class Node {
                v: number;
                constructor(v: number) { this.v = v; }
                static create(v: number) { return new Node(v); }
            }
            "#,
        ),
        (
            "entry",
            r#"
            import fact, { internal } from "fact";
            import Node from "cls";
            export const out = `${fact(5)}|${internal}|${Node.create(9).v}`;
            "#,
        ),
    ]));
    let mut interp = Interpreter::new();
    let exports = settle(interp.run_module_graph("entry", &host).unwrap());
    assert_eq!(as_str(&export(&exports, "out")), "120|24|9");
}

// =====================================================================
// #13: `Object.keys/values/entries/assign`・スプレッド・rest・`for...in` のアクセサ対応
// =====================================================================

#[test]
fn p13_object_accessors_in_keys_values_entries_assign_spread_rest_for_in() {
    let src = r#"
        let getCalls = 0;
        const srcObj = {
            get a() { getCalls++; return 10; },
            b: 20,
            set onlySet(_v: number) {},
        };

        const keys = Object.keys(srcObj).join(",");
        const vals = Object.values(srcObj).map(v => `${v}`).join(",");
        const ents = Object.entries(srcObj).map(([k, v]) => `${k}=${v}`).join(",");

        const forInKeys: string[] = [];
        for (const k in srcObj) forInKeys.push(k);

        const spread = { ...srcObj };
        const spreadStr = `${spread.a},${spread.b},${spread.onlySet}`;

        let aCallsBeforeRest = getCalls;
        const { a, ...rest } = srcObj;
        const restStr = `${a}|${rest.b}|${"a" in rest}|${"onlySet" in rest}|${getCalls - aCallsBeforeRest}`;

        // Object.assign: getter を評価し、dst 側の setter を呼び出す（上書き破壊しない）
        const log: string[] = [];
        const dst: any = {
            _a: 0,
            set a(v: number) { log.push(`set:${v}`); this._a = v * 2; },
            get a() { return this._a; },
        };
        Object.assign(dst, srcObj);
        // setter が生きていることを再代入でも確認
        dst.a = 5;

        // Object.assign({}, [10, 20])
        const fromArr: any = Object.assign({}, [10, 20]);

        export const out = [
            keys,
            vals,
            ents,
            forInKeys.join(","),
            spreadStr,
            restStr,
            `${log.join(",")}/${dst.a}`,
            `${fromArr[0]},${fromArr[1]}`,
        ].join(";");
    "#;
    assert_eq!(
        mod_str(src, "out"),
        "a,b,onlySet;10,20,undefined;a=10,b=20,onlySet=undefined;a,b,onlySet;10,20,undefined;10|20|false|true|1;set:10,set:5/10;10,20"
    );
}

// =====================================================================
// #14: `export type * from "..."` と `import { type }`
// =====================================================================

#[test]
fn p14_export_type_all_and_import_value_named_type() {
    let host = MapHost(HashMap::from([
        (
            "mod",
            r#"
            export const type = "value-type";
            export const num = 42;
            export interface MyIface { x: number }
            "#,
        ),
        (
            "entry",
            r#"
            export type * from "does-not-exist-types";
            export type * as TypesNs from "does-not-exist-types-ns";
            import { type, type MyIface, num } from "mod";
            import { type as aliasedType } from "mod";
            function useIface(v: MyIface): number { return v.x; }
            export const out = `${type}|${aliasedType}|${num}|${useIface({ x: 3 })}`;
            "#,
        ),
    ]));
    let mut interp = Interpreter::new();
    let exports = settle(interp.run_module_graph("entry", &host).unwrap());
    assert_eq!(
        as_str(&export(&exports, "out")),
        "value-type|value-type|42|3"
    );

    // AST 上で export type * の type_only フラグが立っていることを確認
    let m = parse_module(r#"export type * from "./t";"#, "t.ts").unwrap();
    let tsint::ast::StmtKind::ExportAll { type_only, .. } = &m.body[0].kind else {
        panic!("ExportAll expected");
    };
    assert!(*type_only);
}
