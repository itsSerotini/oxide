//! `boa_engine`'s API, as far as `oxide-js` uses it, over V8 (trial; see ../../README.md).
#[path = "../../facade/api.rs"]
mod api;
pub use api::*;
#[path = "v8.rs"]
pub mod eng;
