//! What few elements set, kept apart from the rest of a style.
//!
//! A style is made for every element, on several threads. A value that is the usual one takes a
//! pointer's room, costs nothing to make, and copying it counts nothing that the threads share.

use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, LazyLock};

/// A type with a usual value.
pub trait HasUsual: 'static {
    fn usual() -> &'static Self;
}

/// A value that is the usual one (`None`), or its own, shared by what copies it.
pub struct Usual<T: ?Sized>(Option<Arc<T>>);

impl<T: ?Sized> Usual<T> {
    /// The usual value.
    pub const USUAL: Self = Self(None);

    pub fn new(value: impl Into<Arc<T>>) -> Self {
        Self(Some(value.into()))
    }

    /// Its own value, or a copy of the usual one.
    #[cfg(test)]
    pub(crate) fn into_arc(self) -> Arc<T>
    where
        T: HasUsual + Clone,
    {
        self.0.unwrap_or_else(|| Arc::new(T::usual().clone()))
    }

    /// Whether it is still the usual value. (One of its own may be equal to it.)
    pub fn is_usual(&self) -> bool {
        self.0.is_none()
    }
}

impl<T: ?Sized + HasUsual> Usual<T>
where
    Arc<T>: for<'a> From<&'a T>,
{
    /// The value as something to hold on to. (The usual one is made anew.)
    pub fn shared(&self) -> Arc<T> {
        self.0.clone().unwrap_or_else(|| Arc::from(&**self))
    }
}

impl<T: HasUsual + Clone> Usual<T> {
    /// The value to change: a copy of its own, if it is shared or the usual one.
    pub fn make_mut(&mut self) -> &mut T {
        Arc::make_mut(self.0.get_or_insert_with(|| Arc::new(T::usual().clone())))
    }
}

impl<T: ?Sized + HasUsual> Deref for Usual<T> {
    type Target = T;

    fn deref(&self) -> &T {
        match &self.0 {
            Some(own) => own,
            None => T::usual(),
        }
    }
}

impl<T: ?Sized> Clone for Usual<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: ?Sized> Default for Usual<T> {
    fn default() -> Self {
        Self::USUAL
    }
}

impl<T: ?Sized + HasUsual + PartialEq> PartialEq for Usual<T> {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => true,
            _ => **self == **other,
        }
    }
}

impl<T: ?Sized + HasUsual + fmt::Debug> fmt::Debug for Usual<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

/// Makes the default of a type its usual value.
macro_rules! usual_is_default {
    ($($t:ty),*) => {$(
        impl HasUsual for $t {
            fn usual() -> &'static Self {
                static USUAL: LazyLock<$t> = LazyLock::new(Default::default);
                &USUAL
            }
        }
    )*};
}

usual_is_default!(crate::look::Look, crate::look::TextLook, crate::features::Letters, crate::motion::Motion);

impl HasUsual for [crate::paint::Shadow] {
    fn usual() -> &'static Self {
        &[]
    }
}

impl HasUsual for [crate::grid::TrackEntry] {
    fn usual() -> &'static Self {
        &[]
    }
}

/// Of `grid-auto-rows` and `grid-auto-columns`: one track, `auto`.
impl HasUsual for [crate::grid::Track] {
    fn usual() -> &'static Self {
        const AUTO: &[crate::grid::Track] = &[crate::grid::Track::AUTO];
        AUTO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::Look;

    #[test]
    fn its_own_value_that_is_the_usual_one_is_equal_to_it() {
        let usual = Usual::<Look>::default();
        let mut own = Usual::<Look>::default();
        own.make_mut();
        assert!(!own.is_usual());
        assert!(usual == own);
        own.make_mut().isolated = true;
        assert!(usual != own);
        assert!(!usual.isolated && own.isolated);
    }
}
