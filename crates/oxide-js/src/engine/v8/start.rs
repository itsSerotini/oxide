//! What a page's and a worker's global object start with. The build script (`build.rs`) takes
//! this file in too: it does these steps once and keeps the heap they leave (the snapshot).
//! So nothing here may need more than V8.

use v8::{FunctionCallback, Local, PinScope};

/// Both sides must run V8 with the same ones.
///
/// Turboshaft's loop unrolling also removes the interruption check of loops it finds short,
/// and in V8 15.8 it wrongly takes an endless loop around a short one for such (`for (;;) new
/// Array(1000)`): nothing could stop that script, neither the time limit nor closing its
/// worker. `limits_tests` has the case; try without the flag after an update.
pub const FLAGS: &str = "--no-turboshaft-loop-unrolling";

/// `Intl`'s default locale is `navigator.language`'s.
pub const LOCALE: &str = "en-US";

/// The object the natives are in, until Oxide's scripts have taken it.
const OBJECT: &str = "__oxide";

/// Oxide's scripts leave this function: what needs the page, which isn't there yet while the
/// snapshot is made. It is called once for each global object, and gone after that.
const BEGIN: &str = "__oxide_begin";

/// Whose global object it is. The numbers are the contexts' places in the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Page = 0,
    Worker = 1,
}

const SHARED: (&str, &str) = (include_str!("../../shared.js"), "shared.js");
const MESSAGING: (&str, &str) = (include_str!("../../messaging.js"), "messaging.js");
const NET: (&str, &str) = (include_str!("../../net.js"), "net.js");
const IDB: (&str, &str) = (include_str!("../../idb.js"), "idb.js");
const CACHES: (&str, &str) = (include_str!("../../caches.js"), "caches.js");

impl Kind {
    /// The scripts that build the web APIs, and their names. (The first five are the same in
    /// pages and workers.)
    pub fn scripts(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Kind::Page => &[
                SHARED,
                MESSAGING,
                NET,
                IDB,
                CACHES,
                (include_str!("../../cssom.js"), "cssom.js"),
                (include_str!("../../animations.js"), "animations.js"),
                (include_str!("../../matrix.js"), "matrix.js"),
                (include_str!("../../xml.js"), "xml.js"),
                (include_str!("../../forms.js"), "forms.js"),
                (include_str!("../../permits.js"), "permits.js"),
                (include_str!("../../prelude.js"), "prelude.js"),
            ],
            Kind::Worker => &[SHARED, MESSAGING, NET, IDB, CACHES, (include_str!("../../worker.js"), "worker.js")],
        }
    }

    /// The names of its natives and how many arguments they take, in the order the snapshot
    /// has them. (A test compares the list with the real ones and says what to write there.)
    pub fn natives(self) -> impl Iterator<Item = (&'static str, i32)> {
        let list = include_str!("../../natives.txt");
        let part = list.split("[worker]").nth(self as usize).unwrap_or_default();
        part.lines().filter_map(|l| {
            let (name, len) = l.trim().split_once(' ')?;
            Some((name, len.parse().ok()?))
        })
    }
}

/// The functions that are V8 callbacks themselves, not natives behind [`Callbacks::native`].
pub struct Callbacks {
    /// Calls the native its data points at.
    pub native: FunctionCallback,
    pub all_collection: FunctionCallback,
    /// Pages only.
    pub frames: [(&'static str, FunctionCallback); 4],
}

pub fn string<'s>(scope: &PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    // Only a string over V8's limit (about 512 MB) fails.
    v8::String::new(scope, s).unwrap_or_else(|| v8::String::empty(scope))
}

/// Puts the object with the natives (name, number of arguments, what
/// [`Callbacks::native`] gets) into the global object.
pub fn register<'n>(
    scope: &mut PinScope,
    kind: Kind,
    callbacks: &Callbacks,
    natives: impl Iterator<Item = (&'n str, i32, *mut std::ffi::c_void)>,
) -> Option<()> {
    let object = v8::Object::new(scope);
    for (name, len, data) in natives {
        let data = v8::External::new(scope, data);
        let f = v8::Function::builder_raw(callbacks.native).data(data.into()).length(len);
        let f = f.constructor_behavior(v8::ConstructorBehavior::Throw).build(scope)?;
        let name = string(scope, name);
        f.set_name(name);
        object.set(scope, name.into(), f.into())?;
    }
    let frames = if kind == Kind::Page { &callbacks.frames[..] } else { &[] };
    for &(name, f) in [("allCollection", callbacks.all_collection)].iter().chain(frames) {
        let f = v8::Function::new_raw(scope, f)?;
        let name = string(scope, name);
        object.set(scope, name.into(), f.into())?;
    }
    let name = string(scope, OBJECT);
    scope.get_current_context().global(scope).set(scope, name.into(), object.into())?;
    Some(())
}

/// Browsers offer shared memory only to pages isolated from other origins, which Oxide
/// doesn't support.
pub fn hide_shared_memory(scope: &mut PinScope) {
    let name = string(scope, "SharedArrayBuffer");
    scope.get_current_context().global(scope).delete(scope, name.into());
}

/// The global object gets its page: see [`BEGIN`].
#[allow(dead_code)] // (Not while the snapshot is made.)
pub fn begin(scope: &mut PinScope) -> Option<()> {
    let name = string(scope, BEGIN);
    let global = scope.get_current_context().global(scope);
    let f = global.get(scope, name.into())?;
    global.delete(scope, name.into())?;
    let this = v8::undefined(scope).into();
    Local::<v8::Function>::try_from(f).ok()?.call(scope, this, &[]).map(|_| ())
}
