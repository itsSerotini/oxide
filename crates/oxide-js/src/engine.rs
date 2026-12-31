//! Oxide's interface to its JavaScript engine.
//!
//! Everything engine-specific lives below this module. The rest of the crate sees:
//! - [`Engine`]: one isolated heap and global object, owned by a page or a worker;
//! - [`Native`] functions, which read their arguments through [`Call`] and answer with
//!   plain data ([`Value`]) or an [`Error`] to throw. They never hold engine handles, so
//!   they can't get lifetimes or garbage collection wrong;
//! - [`Module`]s and the [`Loader`] that finds a module's imports.

mod v8;

use std::rc::Rc;
use std::time::Duration;

pub(crate) use self::v8::{Call, Cx, Engine, Import, Kind, Module, Stopper};
pub use self::v8::{Memory, code_fingerprint, precompile};

/// A native function, called from script.
pub(crate) type Native = fn(&mut Call) -> Result<Value>;
pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

/// How a new [`Engine`] is set up.
pub(crate) struct Options {
    /// Whose web APIs [`Engine::set_up`] builds.
    pub kind: Option<Kind>,
    /// Finds imported modules. Without one, every import fails.
    pub loader: Option<Rc<dyn Loader>>,
    /// How long one task may run script before it's stopped (see [`crate::SCRIPT_BUDGET`]).
    pub budget: Duration,
    /// The most memory the heap may take (`None`: the default).
    pub heap_limit: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Self { kind: None, loader: None, budget: crate::SCRIPT_BUDGET, heap_limit: None }
    }
}

/// Finds the modules a module graph needs.
pub(crate) trait Loader {
    /// The module `specifier` names when imported by the module or script called `from`.
    /// `Err` is the message of the `TypeError` the import fails with.
    fn import(&self, cx: &mut Cx, from: &str, specifier: &str) -> Result<Module, String>;

    /// Runs `f`, which imports. Modules that aren't there yet are asked for meanwhile, not
    /// waited for: whether there were any.
    fn without_waiting(&self, f: &mut dyn FnMut()) -> bool {
        f();
        false
    }

    /// `import(specifier)` in `from`, once its modules are there.
    fn later(&self, _cx: &mut Cx, _from: &str, _specifier: &str, _import: Import) {}
}

/// Plain data crossing between Rust and script.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    /// A `Uint8Array` with its own buffer.
    Bytes(Vec<u8>),
    /// An `ArrayBuffer` of this memory, which isn't copied.
    Memory(Memory),
    List(Vec<Value>),
}

impl Value {
    pub fn list<T: Into<Value>>(items: impl IntoIterator<Item = T>) -> Self {
        Self::List(items.into_iter().map(Into::into).collect())
    }

    /// JavaScript's `ToBoolean`.
    pub fn truthy(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Num(n) => *n != 0.0 && !n.is_nan(),
            Self::Str(s) => !s.is_empty(),
            Self::Bytes(_) | Self::Memory(_) | Self::List(_) => true,
        }
    }
}

macro_rules! from_number {
    ($($t:ty),*) => {$(
        impl From<$t> for Value {
            fn from(v: $t) -> Self { Self::Num(v as f64) }
        }
    )*};
}
from_number!(f64, f32, i32, u32, u16, u8, u64, usize);

impl From<()> for Value {
    fn from((): ()) -> Self {
        Self::Undefined
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::Str(v.to_owned())
    }
}
impl From<&String> for Value {
    fn from(v: &String) -> Self {
        Self::Str(v.clone())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}
impl From<Memory> for Value {
    fn from(v: Memory) -> Self {
        Self::Memory(v)
    }
}
impl From<Vec<u8>> for Value {
    fn from(v: Vec<u8>) -> Self {
        Self::Bytes(v)
    }
}
/// `None` is `null`.
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Null, Into::into)
    }
}

/// What a native function throws.
#[derive(Debug)]
pub(crate) enum Error {
    /// A new `Error`, `TypeError` or `RangeError` with this message.
    Plain(String),
    Type(String),
    Range(String),
    /// Script the native ran (converting an argument, say) threw: that exception goes on.
    Pending(self::v8::Pending),
}

/// Most elements a native reads from an array argument.
const MAX_ITEMS: u32 = 1 << 24;

impl Call<'_, '_, '_> {
    /// Argument `i` as a string: `""` when it's missing, `undefined` or `null`.
    pub fn str(&mut self, i: usize) -> Result<String> {
        Ok(self.opt_str(i)?.unwrap_or_default())
    }
}
