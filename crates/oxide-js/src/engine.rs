//! Oxide's interface to its JavaScript engine.
//!
//! Everything engine-specific lives below this module. The rest of the crate sees:
//! - [`Engine`]: one isolated heap and global object, owned by a page or a worker;
//! - [`Native`] functions, which read their arguments through [`Call`] and answer with
//!   plain data ([`Value`]) or an [`Error`] to throw. They never hold engine handles, so
//!   they can't get lifetimes or garbage collection wrong;
//! - [`Module`]s and the [`Loader`] that finds a module's imports.

#[cfg(feature = "boa")]
mod boa;
#[cfg(not(feature = "boa"))]
mod v8;

use std::rc::Rc;
use std::time::Duration;

#[cfg(not(feature = "boa"))]
use self::v8 as imp;
#[cfg(feature = "boa")]
use boa as imp;

pub(crate) use imp::{Call, Cx, Engine, Module, Stopper};

/// A native function, called from script.
pub(crate) type Native = fn(&mut Call) -> Result<Value>;
pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

/// How a new [`Engine`] is set up.
pub(crate) struct Options {
    /// Finds imported modules. Without one, every import fails (workers).
    pub loader: Option<Rc<dyn Loader>>,
    /// How long one task may run script before it's stopped (see [`crate::SCRIPT_BUDGET`]).
    pub budget: Duration,
    /// The most memory the heap may take (`None`: the default).
    pub heap_limit: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Self { loader: None, budget: crate::SCRIPT_BUDGET, heap_limit: None }
    }
}

/// Finds the modules a module graph needs.
pub(crate) trait Loader {
    /// The module `specifier` names when imported by the module or script called `from`.
    /// `Err` is the message of the `TypeError` the import fails with.
    fn import(&self, cx: &mut Cx, from: &str, specifier: &str) -> Result<Module, String>;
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
            Self::Bytes(_) | Self::List(_) => true,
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
    Pending(imp::Pending),
}

/// Most elements a native reads from an array argument.
const MAX_ITEMS: u32 = 1 << 24;

impl Call<'_, '_, '_> {
    /// Argument `i` as a string: `""` when it's missing, `undefined` or `null`.
    pub fn str(&mut self, i: usize) -> Result<String> {
        Ok(self.opt_str(i)?.unwrap_or_default())
    }
}
