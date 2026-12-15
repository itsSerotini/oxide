//! JavaScript runtime and Web APIs (Phase 4).
//!
//! The engine sits behind [`ScriptEngine`] so `boa_engine` (pure Rust) can later be
//! swapped for V8 or QuickJS bindings without touching the DOM bindings.

/// Minimal engine abstraction. Grows with the event loop in Phase 4.
pub trait ScriptEngine {
    type Error: std::error::Error;
    /// Evaluates a classic script and returns its completion value as a string.
    fn eval(&mut self, source: &str) -> Result<String, Self::Error>;
}
