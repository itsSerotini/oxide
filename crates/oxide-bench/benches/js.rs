//! Criterion benchmarks for JavaScript as pages run it: `oxide_js::Runtime`, with a new
//! page (not timed) for every run. A bundle, and hot calls, property accesses, iteration and
//! closures.

use std::hint::black_box;

/// The allocator the browser ships with (`crates/oxide/src/main.rs`).
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use oxide_bench::{js_bundle, page};

const PLAIN_CALLS_JS: &str = r#"
"use strict";
function add(a, b) { return a + b; }
let sum = 0;
for (let i = 0; i < 200000; i++) {
    sum = add(sum, i & 7);
}
sum;
"#;

const APPLY_CALLS_JS: &str = r#"
"use strict";
function add(a, b) { return a + b; }
const args = [0, 0];
let sum = 0;
for (let i = 0; i < 100000; i++) {
    args[0] = sum;
    args[1] = i & 7;
    sum = add.apply(null, args);
}
sum;
"#;

const METHOD_PROP_JS: &str = r#"
"use strict";
const obj = {
    x: 1,
    y: 2,
    step(d) {
        this.x = (this.x + d) & 65535;
        this.y = (this.y + this.x) & 65535;
        return this.y;
    }
};
let sum = 0;
for (let i = 0; i < 100000; i++) {
    sum += obj.step(i & 7);
}
sum;
"#;

const FOR_OF_ARRAY_JS: &str = r#"
"use strict";
const arr = new Array(100000);
for (let i = 0; i < 100000; i++) {
    arr[i] = i & 7;
}
let sum = 0;
for (const x of arr) {
    sum += x;
}
sum;
"#;

const MEGA_SET_JS: &str = r#"
"use strict";
const objs = [];
for (let i = 0; i < 16; i++) { const o = {}; o["k" + i] = i; o.v = 0; o.w = 1; objs.push(o); }
function bump(o, x) { o.v = x; o.w = o.v + 1; return o.w; }
let sum = 0;
for (let i = 0; i < 100000; i++) {
    sum += bump(objs[i & 15], i & 7);
}
sum;
"#;

const NATIVE_CALLS_JS: &str = r#"
"use strict";
const a = [];
const str = "abcdefgh";
let sum = 0;
for (let i = 0; i < 100000; i++) {
    sum += Math.max(i & 7, 3) + Math.min(i, 2) + str.charCodeAt(i & 7);
    a.push(i);
    sum += a.pop();
}
sum;
"#;

const CLOSURES_JS: &str = r#"
"use strict";
function makeAdder(base) {
    return function (x) { return base + x; };
}
let sum = 0;
for (let i = 0; i < 20000; i++) {
    const fn = makeAdder(i & 15);
    sum += fn(i & 7);
}
sum;
"#;

fn bench_js_bundle(c: &mut Criterion) {
    let src = js_bundle(2000);
    let mut group = c.benchmark_group("js");
    group.sample_size(10);
    group.throughput(Throughput::Bytes(src.len() as u64));

    // The engine compiles functions when they're first called, so compiling and running
    // can't be told apart.
    group.bench_function("eval_all", |b| {
        b.iter_batched(
            page,
            |mut page| {
                let value = page.eval(black_box(&src)).expect("eval bundle");
                (value, page)
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

fn bench_js_calls(c: &mut Criterion) {
    let cases = [
        ("plain_calls", PLAIN_CALLS_JS),
        ("apply_calls", APPLY_CALLS_JS),
        ("method_prop", METHOD_PROP_JS),
        ("for_of_array", FOR_OF_ARRAY_JS),
        ("closures", CLOSURES_JS),
        ("mega_set", MEGA_SET_JS),
        ("native_calls", NATIVE_CALLS_JS),
    ];

    let mut group = c.benchmark_group("js_calls");
    group.sample_size(10);

    for (name, script) in cases {
        group.bench_function(name, |b| {
            b.iter_batched(
                page,
                |mut page| {
                    let value = page.eval(black_box(script)).expect("eval microbench");
                    (value, page)
                },
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_js_bundle, bench_js_calls);
criterion_main!(benches);
