//! What V8 compiled of a script, kept for the next visit.
//!
//! V8 reads such code without checking that it is what a compiler would make: whoever writes
//! it decides what the page does. So a page's process never makes any. [`precompile`] runs in
//! a process of its own that gets one script's text and nothing else (`oxide_core::code`).

use std::sync::LazyLock;

use v8::script_compiler::{self, CachedData, CompileOptions, NoCacheReason, Source};
use v8::{Local, PinScope};

use super::super::Options;
use super::{Engine, origin, snapshot, start};

/// Compiles a script (as a module, if `module`): all of it, functions that aren't called too.
/// `None` if it can't be.
pub fn precompile(text: &str, module: bool) -> Option<Vec<u8>> {
    let mut engine = Engine::new(Options::default());
    let made = engine.attempt(|scope| {
        let code = v8::String::new(scope, text)?;
        // (Whose it is doesn't matter: a script has the name it is loaded with.)
        let mut source = Source::new(code, Some(&origin(scope, "", module)));
        let (how, why) = (CompileOptions::EagerCompile, NoCacheReason::NoReason);
        let data = if module {
            let m = script_compiler::compile_module2(scope, &mut source, how, why)?;
            m.get_unbound_module_script(scope).create_code_cache()
        } else {
            script_compiler::compile_unbound_script(scope, &mut source, how, why)?.create_code_cache()
        };
        data.map(|d| d.to_vec())
    });
    made.ok()
}

/// Says which V8 kept code is for: with another version, other flags or another snapshot
/// this is different.
pub fn fingerprint() -> &'static [u8] {
    static IT: LazyLock<Vec<u8>> = LazyLock::new(|| {
        let mut h = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
        let own = std::env::var("OXIDE_V8_FLAGS").unwrap_or_default();
        for part in [v8::V8::get_version(), start::FLAGS, &own] {
            h.update(part.as_bytes());
            h.update(&[0]);
        }
        h.update(snapshot::blob());
        h.finish().as_ref().to_vec()
    });
    &IT
}

/// Has V8 make `script` of a source: from kept code, if it takes that.
pub(super) fn compile_with<'s, T>(
    scope: &PinScope<'s, '_>,
    text: &str,
    code: Option<&[u8]>,
    origin: &v8::ScriptOrigin,
    compile: impl Fn(&PinScope<'s, '_>, &mut Source, CompileOptions, NoCacheReason) -> Option<Local<'s, T>>,
) -> Option<Local<'s, T>> {
    let text = v8::String::new(scope, text)?;
    let why = NoCacheReason::NoReason;
    let Some(code) = code else {
        return compile(scope, &mut Source::new(text, Some(origin)), CompileOptions::NoCompileOptions, why);
    };
    let mut source = Source::new_with_cached_data(text, Some(origin), CachedData::new(code));
    let made = compile(scope, &mut source, CompileOptions::ConsumeCodeCache, why);
    // (Then it has compiled the text.)
    if source.get_cached_data().is_none_or(CachedData::rejected) {
        tracing::debug!(bytes = code.len(), "kept code that doesn't fit");
    }
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = "function add(a, b) { return a + b } globalThis.got = [1, 2, 3].reduce(add) + (() => ' and more')();";

    /// What `text` leaves in `got`, and whether V8 took the code.
    fn run(text: &str, code: &[u8]) -> (String, bool) {
        let mut e = Engine::new(Options::default());
        let taken = e.enter(|scope| {
            let text = v8::String::new(scope, text).unwrap();
            let mut source = Source::new_with_cached_data(text, Some(&origin(scope, "x", false)), CachedData::new(code));
            script_compiler::compile(scope, &mut source, CompileOptions::ConsumeCodeCache, NoCacheReason::NoReason);
            !source.get_cached_data().unwrap().rejected()
        });
        let script = e.compile(text, Some(code), "https://a.example/x.js").expect("it compiles");
        e.run_reporting(&script, "").expect("it runs");
        (e.eval_to_string("got").unwrap(), taken)
    }

    #[test]
    fn kept_code_runs_as_the_script_does() {
        let code = precompile(SCRIPT, false).expect("it compiles");
        assert_eq!(run(SCRIPT, &code), ("6 and more".into(), true));
        assert!(precompile("function (", false).is_none());
        assert!(precompile("import x from 'y'", false).is_none());
    }

    #[test]
    fn code_that_does_not_fit_is_compiled_again() {
        let code = precompile(SCRIPT, false).unwrap();
        let other = "globalThis.got = 'another script'";
        assert_eq!(run(other, &code), ("another script".into(), false));
        // As a module it is something else.
        let module = precompile(SCRIPT, true).unwrap();
        assert!(!run(SCRIPT, &module).1);
        for broken in [&[][..], &[0; 64], &code[..16], &b"not code at all, but longer than a header is".repeat(9)] {
            assert_eq!(run(SCRIPT, broken), ("6 and more".into(), false));
        }
        // That of another V8 says so at its start.
        let mut old = code.clone();
        old[4] ^= 1;
        assert!(!run(SCRIPT, &old).1);
    }

    #[test]
    fn modules_take_kept_code_too() {
        let text = "export const n = 40 + 2; globalThis.got = String(n) + import.meta.url";
        let code = precompile(text, true).unwrap();
        for kept in [Some(&code[..]), Some(&code[..20]), None] {
            let mut e = Engine::new(Options::default());
            let m = e.compile_module(text, kept, "https://a.example/m.js").unwrap();
            e.load_module(&m).unwrap();
            e.evaluate_module(&m).unwrap();
            assert_eq!(e.eval_to_string("got").unwrap(), "42https://a.example/m.js");
        }
    }
}
