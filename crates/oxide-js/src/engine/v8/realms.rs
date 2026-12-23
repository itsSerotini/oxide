//! Realms: the page's global object, and those of same-origin frames inside it.
//!
//! Every realm is a V8 context in the page's isolate, so its scripts can hold and use
//! each other's objects directly. Only documents of one origin ever share an isolate: the
//! browser starts another process for the rest, and here they are at most a [stub](remote).
//!
//! A frame's *window* (its global proxy) outlives its documents: `iframe.contentWindow`
//! is the same object before and after the frame navigates. V8 gives each context a proxy
//! and lets a later context take it over, which is what [`create`] does.

use std::cell::RefCell;
use std::rc::Rc;

use v8::{Global, Local, PinScope};

use super::super::Native;
use super::{Engine, compile, register, shared, string};
use crate::natives;

/// The page's own realm.
pub(super) const PAGE: u32 = 0;

/// Marks a context with its realm. Dropped with the context, once nothing can use it.
struct Tag(u32);

impl Drop for Tag {
    fn drop(&mut self) {
        natives::realm_gone(self.0);
    }
}

/// The frame an element shows, by the realm the element is in and its node.
pub(super) type Key = (u32, u32);

pub(super) struct Frame {
    window: Global<v8::Object>,
    /// The context the window belongs to now.
    context: Global<v8::Context>,
    /// Its realm, unless it's closed or another origin's.
    realm: Option<u32>,
}

/// What a page's global objects start with.
pub(crate) struct Setup {
    pub object: &'static str,
    pub natives: Vec<(&'static str, Native, usize)>,
    /// Scripts that build the web APIs, and their names.
    pub scripts: &'static [(&'static str, &'static str)],
}

#[derive(Default)]
pub(super) struct Prepared {
    setup: Option<Setup>,
    /// The scripts, compiled once for every realm.
    scripts: RefCell<Vec<Global<v8::UnboundScript>>>,
}

fn realm_of(context: Local<v8::Context>) -> Option<u32> {
    context.get_slot::<Tag>().map(|t| t.0)
}

/// While this lives, natives work on the document of the realm `context` belongs to.
pub(super) struct InRealm(Option<u32>);

impl InRealm {
    pub fn of(context: Local<v8::Context>) -> Self {
        if !natives::many_realms() {
            return Self(None);
        }
        Self(realm_of(context).map(natives::switch))
    }
}

impl Drop for InRealm {
    fn drop(&mut self) {
        if let Some(r) = self.0 {
            natives::switch(r);
        }
    }
}

fn prepare(scope: &mut PinScope, realm: u32) -> Option<()> {
    let shared = shared(scope);
    let prepared = shared.prepared.borrow().clone();
    let setup = prepared.setup.as_ref()?;
    let context = scope.get_current_context();
    context.set_slot(Rc::new(Tag(realm)));
    let object = register(scope, &setup.natives);
    for (name, f) in FRAME_NATIVES {
        let f = f(scope)?;
        let name = string(scope, name);
        object.set(scope, name.into(), f.into());
    }
    let name = string(scope, setup.object);
    context.global(scope).set(scope, name.into(), object.into());
    let known = prepared.scripts.borrow().len();
    for (i, (src, name)) in setup.scripts.iter().enumerate() {
        let script = if i < known {
            let s = Local::new(scope, &prepared.scripts.borrow()[i]);
            s.bind_to_current_context(scope)
        } else {
            let s = compile(scope, src, name)?;
            let unbound = s.get_unbound_script(scope);
            prepared.scripts.borrow_mut().push(Global::new(scope, unbound));
            s
        };
        script.run(scope)?;
    }
    Some(())
}

type Build = for<'s, 'i> fn(&mut PinScope<'s, 'i>) -> Option<Local<'s, v8::Function>>;
const FRAME_NATIVES: &[(&str, Build)] = &[
    ("frameWindow", |s| v8::Function::new(s, frame_window)),
    ("openFrame", |s| v8::Function::new(s, open_frame)),
    ("parentWindow", |s| v8::Function::new(s, parent_window)),
    ("callerWindow", |s| v8::Function::new(s, caller_window)),
];

fn here(scope: &PinScope) -> u32 {
    realm_of(scope.get_current_context()).unwrap_or(PAGE)
}

fn key(scope: &PinScope, args: &v8::FunctionCallbackArguments) -> Key {
    (here(scope), args.get(0).uint32_value(scope).unwrap_or(u32::MAX))
}

/// `frameWindow(iframe)`: the window it shows, if one was made in this isolate.
fn frame_window<'s>(scope: &mut PinScope<'s, '_>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
    let key = key(scope, &args);
    if let Some(f) = shared(scope).frames.borrow().get(&key) {
        rv.set(Local::new(scope, &f.window).into());
    }
}

/// `openFrame(iframe)`: gives it its initial `about:blank` document, and answers its window.
fn open_frame<'s>(scope: &mut PinScope<'s, '_>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
    let key = key(scope, &args);
    let Some(realm) = natives::install_blank(key.0, key.1) else { return };
    let limits = shared(scope).limits.clone();
    limits.exempt(|| create(scope, realm, key));
    if let Some(f) = shared(scope).frames.borrow().get(&key) {
        rv.set(Local::new(scope, &f.window).into());
    }
}

/// `parentWindow()`: the window of the page this frame is in, if that is same-origin.
fn parent_window<'s>(scope: &mut PinScope<'s, '_>, _: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
    let shared = shared(scope);
    let me = here(scope);
    let parent = shared.frames.borrow().iter().find(|(_, f)| f.realm == Some(me)).map(|(k, _)| k.0);
    if let Some(c) = parent.and_then(|p| shared.realms.borrow().get(&p).cloned()) {
        let c = Local::new(scope, c);
        rv.set(c.global(scope).into());
    }
}

/// `callerWindow()`: the window of the script that is running.
fn caller_window<'s>(scope: &mut PinScope<'s, '_>, _: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
    let caller = scope.get_entered_or_microtask_context();
    rv.set(caller.global(scope).into());
}

/// A context for the frame at `key`, taking over its window if it has one.
fn context_for<'s>(scope: &mut PinScope<'s, '_>, key: Key) -> Local<'s, v8::Context> {
    let shared = shared(scope);
    let old = shared.frames.borrow_mut().remove(&key);
    let window = old.map(|f| {
        Local::new(scope, &f.context).detach_global();
        Local::new(scope, &f.window).into()
    });
    let context = v8::Context::new(scope, v8::ContextOptions { global_object: window, ..Default::default() });
    // Contexts that share a token may use each other's objects. All of an isolate's do:
    // see the module's documentation.
    let page = shared.realms.borrow().get(&PAGE).cloned().expect("the page's realm lives as long as the engine");
    let token = Local::new(scope, page).get_security_token(scope);
    context.set_security_token(token);
    context
}

/// Makes `realm` (whose document is installed) the one the frame at `key` shows.
fn create(scope: &mut PinScope, realm: u32, key: Key) {
    let shared = shared(scope);
    let context = context_for(scope, key);
    let frame = Frame { window: Global::new(scope, context.global(scope)), context: Global::new(scope, context), realm: Some(realm) };
    shared.realms.borrow_mut().insert(realm, frame.context.clone());
    shared.frames.borrow_mut().insert(key, frame);
    let was = natives::switch(realm);
    let ok = {
        let scope = &mut v8::ContextScope::new(scope, context);
        hide_shared_memory(scope);
        v8::tc_scope!(let tc, scope);
        prepare(tc, realm).is_some()
    };
    natives::switch(was);
    if !ok {
        tracing::warn!(realm, "a frame's web APIs couldn't be set up");
    }
}

/// Browsers offer shared memory only to pages isolated from other origins, which Oxide
/// doesn't support.
pub(super) fn hide_shared_memory(scope: &mut PinScope) {
    let name = string(scope, "SharedArrayBuffer");
    scope.get_current_context().global(scope).delete(scope, name.into());
}

impl Engine {
    /// Builds the page's global object. `Err`: a bug in Oxide, not in the page.
    pub fn set_up(&mut self, setup: Setup) -> Result<(), String> {
        *self.shared.prepared.borrow_mut() = Rc::new(Prepared { setup: Some(setup), scripts: RefCell::default() });
        self.attempt(|scope| prepare(scope, PAGE))
    }

    /// Everything else here works on this realm from now on. Answers the one before.
    pub fn select(&mut self, realm: u32) -> u32 {
        if !self.shared.realms.borrow().contains_key(&realm) {
            return self.current;
        }
        natives::switch(realm);
        std::mem::replace(&mut self.current, realm)
    }

    /// The realm the other methods work on.
    pub fn realm(&self) -> u32 {
        self.current
    }

    pub fn has_realm(&self, realm: u32) -> bool {
        self.shared.realms.borrow().contains_key(&realm)
    }

    /// The realm a frame shows.
    pub fn frame_realm(&self, key: Key) -> Option<u32> {
        self.shared.frames.borrow().get(&key).and_then(|f| f.realm)
    }

    /// Shows `realm`, whose document is installed, in the frame at `key`.
    pub fn show_frame(&mut self, realm: u32, key: Key) {
        let shared = self.shared.clone();
        shared.limits.exempt(|| self.enter(|scope| create(scope, realm, key)));
    }

    /// The realm's scripts are over. With `gone` its element is too: whoever still holds
    /// the window keeps the document, but the frame is forgotten.
    pub fn close_realm(&mut self, realm: u32, gone: bool) {
        let shared = self.shared.clone();
        // The frames inside go with it.
        let inner: Vec<(Key, Option<u32>)> =
            shared.frames.borrow().iter().filter(|(k, _)| k.0 == realm).map(|(k, f)| (*k, f.realm)).collect();
        for (key, child) in inner {
            match child {
                Some(c) => self.close_realm(c, true),
                None => drop(shared.frames.borrow_mut().remove(&key)),
            }
        }
        shared.realms.borrow_mut().remove(&realm);
        let mut frames = shared.frames.borrow_mut();
        if let Some(key) = frames.iter().find(|(_, f)| f.realm == Some(realm)).map(|(k, _)| *k) {
            if gone {
                frames.remove(&key);
            } else if let Some(f) = frames.get_mut(&key) {
                f.realm = None;
            }
        }
        drop(frames);
        natives::close(realm);
    }

    /// The frame at `key` shows another origin's document, which runs in another process.
    /// A window scripts already hold becomes a stub: `fill(window, iframe)`, a function of
    /// the parent, gives it the few members other origins may use.
    pub fn frame_is_remote(&mut self, key: Key, fill: &str) {
        if !self.shared.frames.borrow().contains_key(&key) {
            return;
        }
        let shared = self.shared.clone();
        let _ = self.attempt(|scope| {
            let context = context_for(scope, key);
            let window = context.global(scope);
            let frame = Frame { window: Global::new(scope, window), context: Global::new(scope, context), realm: None };
            shared.frames.borrow_mut().insert(key, frame);
            let fill = super::global_function(scope, fill)?;
            let this = v8::undefined(scope).into();
            let node = v8::Number::new(scope, key.1 as f64).into();
            fill.call(scope, this, &[window.into(), node]).map(|_| ())
        });
    }
}
