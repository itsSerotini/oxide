//! Small checks of engine features Oxide relies on. Modules, import maps, workers and
//! messaging are covered by running `oxide-js`'s own tests on each engine.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use boa_engine::builtins::is_html_dda::IsHTMLDDA;
use boa_engine::builtins::promise::{OperationType, Promise};
use boa_engine::context::HostHooks;
use boa_engine::property::Attribute;
use boa_engine::{Context, JsObject, Source, js_string};

use super::{direct, ms};

#[derive(Default)]
struct Hooks {
    rejected: Cell<u32>,
    handled: Cell<u32>,
}
impl HostHooks for Hooks {
    fn promise_rejection_tracker(&self, _: &JsObject<Promise>, op: OperationType, _: &mut Context) {
        let c = if matches!(op, OperationType::Reject) { &self.rejected } else { &self.handled };
        c.set(c.get() + 1);
    }
}

fn eval(ctx: &mut Context, src: &str) -> String {
    ctx.eval(Source::from_bytes(src)).map_or_else(|e| format!("threw {e}").replace('\n', " | "), |v| v.display().to_string())
}

pub fn run() {
    let hooks = Rc::new(Hooks::default());
    let mut ctx = Context::builder().host_hooks(hooks.clone()).build().unwrap();

    let all = JsObject::from_proto_and_data(None, IsHTMLDDA);
    ctx.register_global_property(js_string!("all"), all, Attribute::all()).unwrap();
    println!("html_dda {}", eval(&mut ctx, "[typeof all, !all, all == null, all === undefined, (all ?? 'x') !== 'x'].join()"));

    eval(&mut ctx, "globalThis.log = []; Promise.resolve().then(() => log.push('job')); log.push('sync')");
    let before = eval(&mut ctx, "log.join()");
    ctx.run_jobs().unwrap();
    println!("microtasks before_checkpoint={before} after={}", eval(&mut ctx, "log.join()"));

    eval(&mut ctx, "globalThis.p = Promise.reject(1); Promise.reject(2)");
    eval(&mut ctx, "p.catch(() => {})");
    ctx.run_jobs().unwrap();
    println!("rejections rejected={} handled_later={}", hooks.rejected.get(), hooks.handled.get());

    ctx.runtime_limits_mut().set_loop_iteration_limit(10_000);
    let t = Instant::now();
    let r = eval(&mut ctx, "try { while (true) {} } catch (e) { 'caught' } finally { globalThis.fin = 1 }");
    println!("runaway {r} after {:.0} ms, then {}", ms(t.elapsed()), eval(&mut ctx, "1 + 1"));
    ctx.runtime_limits_mut().set_loop_iteration_limit(1 << 28);
    println!("deep_recursion {}", eval(&mut ctx, "(function f(n) { return n ? 1 + f(n - 1) : 0; })(3000)"));
    println!("infinite_recursion {}", eval(&mut ctx, "try { (function f() { f(); })() } catch (e) { e.name }"));
    println!("annex_b {}", eval(&mut ctx, "[escape('é'), 'x'.big(), typeof Intl, typeof WebAssembly, typeof SharedArrayBuffer].join()"));
    drop(ctx);

    println!("finalizers {}", direct::finalizers());

    let t = Instant::now();
    let work = "let o = {}; for (let i = 0; i < 300000; i++) o['k' + (i % 100)] = i; Object.keys(o).length";
    let hs: Vec<_> = (0..4)
        .map(|_| std::thread::Builder::new().stack_size(16 << 20).spawn(move || eval(&mut Context::default(), work)).unwrap())
        .collect();
    let out: Vec<String> = hs.into_iter().map(|h| h.join().unwrap()).collect();
    println!("threads {} in {:.0} ms", out.join(","), ms(t.elapsed()));
}
