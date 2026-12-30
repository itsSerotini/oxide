//! Makes the snapshot that pages and workers start from: V8's heap after Oxide's own scripts
//! have built the web APIs in it (HANDOFF.md, "Phase 28"). This program links the same V8 as
//! Oxide, so the two always fit.

#[path = "src/engine/v8/start.rs"]
mod start;

use std::ffi::c_void;
use std::path::Path;

use start::{Callbacks, Kind};
use v8::{ExternalReference, FunctionCallback, MapFnTo, PinScope};

type Args<'a, 's> = v8::FunctionCallbackArguments<'s>;

/// The snapshot only says which native a function is, by its place in the list. There is no
/// page to ask yet, so none may be called: that would be for `__oxide_begin`.
fn too_early(scope: &mut PinScope, what: &str) {
    let lines: Vec<_> = v8::StackTrace::current_stack_trace(scope, 6)
        .map(|t| (0..t.get_frame_count()).filter_map(|i| t.get_frame(scope, i)).map(|f| f.get_line_number()).collect())
        .unwrap_or_default();
    let text = format!("{what} was called while the snapshot is made (lines {lines:?}): move it to __oxide_begin");
    let text = start::string(scope, &text);
    let e = v8::Exception::error(scope, text);
    scope.throw_exception(e);
}

/// What stands for native number `n`: never followed, only looked up.
fn place(n: usize) -> *mut c_void {
    (0x1_0000 + n * 16) as *mut c_void
}

fn native<'s>(scope: &mut PinScope<'s, '_>, args: Args<'_, 's>, _: v8::ReturnValue) {
    let n = v8::Local::<v8::External>::try_from(args.data()).map_or(0, |d| (d.value() as usize - 0x1_0000) / 16);
    let name = Kind::Page.natives().chain(Kind::Worker.natives()).nth(n).map_or("?", |(name, _)| name);
    too_early(scope, name);
}

macro_rules! stand_ins {
    ($($name:ident)*) => {$(
        fn $name(scope: &mut PinScope, _: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
            too_early(scope, stringify!($name));
        }
    )*};
}
stand_ins!(all_collection frame_window open_frame parent_window caller_window);

fn callbacks() -> Callbacks {
    let cb = |f: FunctionCallback| f;
    Callbacks {
        native: cb(native.map_fn_to()),
        all_collection: cb(all_collection.map_fn_to()),
        frames: [
            ("frameWindow", cb(frame_window.map_fn_to())),
            ("openFrame", cb(open_frame.map_fn_to())),
            ("parentWindow", cb(parent_window.map_fn_to())),
            ("callerWindow", cb(caller_window.map_fn_to())),
        ],
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/engine/v8/start.rs");
    println!("cargo:rerun-if-changed=src/natives.txt");
    for (_, name) in Kind::Page.scripts().iter().chain(Kind::Worker.scripts()) {
        println!("cargo:rerun-if-changed=src/{name}");
    }
    let out = std::env::var_os("OUT_DIR").expect("cargo sets it");
    // For another kind of computer it can't be made here: pages run the scripts themselves.
    let blob = if std::env::var("HOST") == std::env::var("TARGET") { snapshot() } else { Vec::new() };
    std::fs::write(Path::new(&out).join("snapshot.bin"), blob).expect("the snapshot is written");
}

fn snapshot() -> Vec<u8> {
    v8::icu::set_default_locale(start::LOCALE);
    v8::V8::set_flags_from_string(start::FLAGS);
    v8::V8::initialize_platform(v8::new_default_platform(0, false).make_shared());
    v8::V8::initialize();

    let callbacks = callbacks();
    let (page, worker) = (Kind::Page.natives().count(), Kind::Worker.natives().count());
    // The same order as in `snapshot.rs`.
    let mut known = vec![ExternalReference { function: callbacks.native }, ExternalReference { function: callbacks.all_collection }];
    known.extend(callbacks.frames.iter().map(|f| ExternalReference { function: f.1 }));
    known.extend((0..page + worker).map(|n| ExternalReference { pointer: place(n) }));

    let mut isolate = v8::Isolate::snapshot_creator(Some(known.into()), None);
    {
        v8::scope!(let scope, &mut isolate);
        let plain = v8::Context::new(scope, Default::default());
        scope.set_default_context(plain);
        for (kind, first) in [(Kind::Page, 0), (Kind::Worker, page)] {
            let context = v8::Context::new(scope, Default::default());
            {
                let scope = &mut v8::ContextScope::new(scope, context);
                v8::tc_scope!(let tc, scope);
                start::hide_shared_memory(tc);
                let natives = kind.natives().enumerate().map(|(i, (name, len))| (name, len, place(first + i)));
                start::register(tc, kind, &callbacks, natives).expect("the natives are registered");
                for (src, name) in kind.scripts() {
                    let code = v8::String::new(tc, src).expect("a script's text");
                    let resource = start::string(tc, name).into();
                    let origin = v8::ScriptOrigin::new(tc, resource, 0, 0, false, -1, None, false, false, false, None);
                    let ran = v8::Script::compile(tc, code, Some(&origin)).and_then(|s| s.run(tc));
                    if ran.is_none() {
                        let e = tc.exception().map(|e| e.to_rust_string_lossy(tc)).unwrap_or_default();
                        let line = tc.message().and_then(|m| m.get_line_number(tc)).unwrap_or(0);
                        panic!("{name}:{line}: {e}");
                    }
                    tc.perform_microtask_checkpoint();
                }
            }
            assert_eq!(scope.add_context(context), kind as usize, "contexts are in order");
        }
    }
    let blob = isolate.create_blob(v8::FunctionCodeHandling::Keep).expect("a snapshot");
    // Else every process would have the same seed for its hash tables, which a page could use
    // to make them slow.
    assert!(blob.can_be_rehashed(), "the snapshot has something in it that fixes the hash seed");
    blob.to_vec()
}
