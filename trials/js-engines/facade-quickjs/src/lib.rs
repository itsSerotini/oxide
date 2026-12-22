//! `boa_engine`'s API, as far as `oxide-js` uses it, over QuickJS-ng (trial; see
//! ../../README.md).
#[path = "../../facade/api.rs"]
mod api;
pub use api::*;
#[path = "quickjs.rs"]
pub mod eng;
