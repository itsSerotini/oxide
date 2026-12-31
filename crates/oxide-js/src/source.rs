//! A script on its way to the engine.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::blob::Blob;

/// A script's text, and what V8 made of it on an earlier visit, if the browser kept that.
/// The text always counts: code that doesn't fit it is compiled again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub text: Arc<str>,
    pub code: Option<Arc<Blob>>,
}

impl From<String> for Source {
    fn from(text: String) -> Self {
        Self { text: text.into(), code: None }
    }
}

impl From<&str> for Source {
    fn from(text: &str) -> Self {
        Self { text: text.into(), code: None }
    }
}
