//! Spec checks for the interpreter patches in `vendor/boa_engine` (see vendor/README.md):
//! each fast path must behave exactly like the generic path it skips.

use boa_engine::{Context, Source};

fn eval(src: &str) -> String {
    let mut ctx = Context::default();
    ctx.runtime_limits_mut().set_stack_size_limit(crate::VALUE_STACK_LIMIT);
    match ctx.eval(Source::from_bytes(src)) {
        Ok(v) => v.display().to_string(),
        Err(e) => format!("threw {e}"),
    }
}

#[test]
fn array_iteration_fast_path_matches_the_spec() {
    let cases = [
        // Values, keys, entries, holes (read through the prototype chain) and typed arrays.
        ("let o = []; for (const x of [1, 2, 3]) o.push(x); o.join()", "\"1,2,3\""),
        ("[...[1, , 3].keys()].join() + '|' + [...['a', 'b'].entries()].join(';')", "\"0,1,2|0,a;1,b\""),
        ("Array.prototype[1] = 'p'; const r = [...[1, , 3]].join(); delete Array.prototype[1]; r", "\"1,p,3\""),
        ("let s = 0; for (const x of new Uint8Array([5, 6])) s += x; s", "11"),
        // The array grows and shrinks while it's iterated: the length is read every step.
        (
            "const a = [1, 2]; const o = []; for (const x of a) { o.push(x); if (x === 1) a.push(3); if (x === 3) a.length = 0; } o.join()",
            "\"1,2,3\"",
        ),
        // Getters on array elements run, in order.
        ("const a = [0]; Object.defineProperty(a, 1, { get() { return 'g'; } }); [...a].join()", "\"0,g\""),
        // A replaced %ArrayIteratorPrototype%.next is called (no fast path).
        (
            "const P = Object.getPrototypeOf([][Symbol.iterator]()); const n = P.next; \
             P.next = function () { const r = n.call(this); if (!r.done) r.value *= 10; return r; }; \
             const out = [...[1, 2]].join(); P.next = n; out",
            "\"10,20\"",
        ),
        // An own `next` on the iterator object wins too (GetIterator reads it).
        ("const it = [1, 2][Symbol.iterator](); it.next = () => ({ done: true }); [...{ [Symbol.iterator]: () => it }].length", "0"),
        // Destructuring, early exit, and an exhausted iterator stays exhausted.
        ("const [a, , c = 9] = [1, 2]; a + c", "10"),
        ("const it = [1, 2, 3][Symbol.iterator](); for (const x of it) break; [...it].join()", "\"2,3\""),
        ("const it = [1][Symbol.iterator](); [...it]; [...it].length + ':' + JSON.stringify(it.next())", "\"0:{\\\"done\\\":true}\""),
        // yield* over an array hands out real result objects.
        ("function* g() { const r = yield* [7, 8]; return r; } [...g()].join()", "\"7,8\""),
        // An array-like via Array.prototype.values.
        ("[...Array.prototype.values.call({ length: 2, 0: 'x', 1: 'y' })].join()", "\"x,y\""),
        // A detached/out-of-bounds typed array still throws.
        (
            "const b = new ArrayBuffer(4, { maxByteLength: 8 }); const t = new Uint8Array(b, 2); const it = t[Symbol.iterator](); b.resize(1); try { it.next(); 'no' } catch (e) { e.name }",
            "\"TypeError\"",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(eval(src), want, "{src}");
    }
}

#[test]
fn declaration_instantiation_keeps_its_name_rules() {
    // The name lists became hash-backed sets (NameSet): the spec's "if not already
    // declared" checks must give the same results, duplicates included.
    let cases = [
        // A function declaration and a var of the same name: the function wins, the var
        // doesn't reset it.
        ("(function () { var f; function f() { return 1; } return typeof f; })()", "\"function\""),
        // The last of two same-named function declarations is used.
        ("(function () { function f() { return 1; } function f() { return 2; } return f(); })()", "2"),
        // A parameter and a var of the same name share one binding.
        ("(function (a) { var a; return a; })(7)", "7"),
        // `arguments` as a var keeps the arguments object; as a parameter it shadows it.
        ("(function () { var arguments; return arguments.length; })(1, 2)", "2"),
        ("(function (arguments) { return arguments; })(5)", "5"),
        // A function named `arguments` replaces the object.
        ("(function () { function arguments() {} return typeof arguments; })()", "\"function\""),
        // Many names in one function (a bundle): every one is bound.
        (
            &{
                let mut s = String::from("(function () {");
                for i in 0..5000 {
                    s.push_str(&format!("var v{i} = {i}; function f{i}() {{ return {i}; }}\n"));
                }
                s.push_str("var v10 = 'again'; return v4999 + f4999() + v10; })()");
                s
            },
            "\"9998again\"",
        ),
        // Global scripts: var/function names and a lexical clash still throw.
        ("var g1 = 1; function g2() {} typeof g1 + typeof g2", "\"numberfunction\""),
    ];
    for (src, want) in cases {
        assert_eq!(eval(src), want, "{src}");
    }
    assert!(eval("let dup = 1; eval('var dup = 2')").starts_with("threw SyntaxError"));
}

#[test]
fn apply_fast_path_matches_the_spec() {
    let cases = [
        ("function f(a, b, c) { return [a, b, c].join(); } f.apply(null, [1, 'x', true])", "\"1,x,true\""),
        // Holes read through the prototype chain; trailing holes are undefined.
        (
            "Array.prototype[1] = 'p'; const r = (function () { return [...arguments].join(); }).apply(null, [0, , 2, ,]); delete Array.prototype[1]; r",
            "\"0,p,2,\"",
        ),
        // Accessor elements run.
        (
            "const a = [1]; Object.defineProperty(a, 1, { get() { return 'g'; } }); Math.max.apply(null, [3, 9]) + (function () { return arguments[1]; }).apply(null, a)",
            "\"9g\"",
        ),
        // Mapped arguments alias their parameters; the aliased value is what's passed on.
        (
            "function inner() { return [...arguments].join(); } function outer(a) { a = 'changed'; return inner.apply(null, arguments); } outer('orig', 2)",
            "\"changed,2\"",
        ),
        (
            "function inner() { return [...arguments].join(); } function outer(a) { 'use strict'; a = 'changed'; return inner.apply(null, arguments); } outer('orig', 2)",
            "\"orig,2\"",
        ),
        // Array-likes, typed arrays, proxies and Reflect.apply.
        ("(function () { return arguments.length + ':' + arguments[1]; }).apply(null, { length: 2, 1: 'b' })", "\"2:b\""),
        ("Math.max.apply(null, new Uint8Array([4, 200, 7]))", "200"),
        ("const p = new Proxy([1, 2], { get(t, k) { return k === 'length' ? 2 : t[k] * 10; } }); Math.max.apply(null, p)", "20"),
        ("Reflect.apply(Math.min, null, [5, 3, 8])", "3"),
        // A length that doesn't match the storage (set larger) reads undefined past the end.
        (
            "const a = [1, 2]; a.length = 4; (function () { return arguments.length + ':' + arguments[3]; }).apply(null, a)",
            "\"4:undefined\"",
        ),
        // Bad argument lists still throw.
        ("try { (function () {}).apply(null, 5); 'no' } catch (e) { e.name }", "\"TypeError\""),
    ];
    for (src, want) in cases {
        assert_eq!(eval(src), want, "{src}");
    }
}
