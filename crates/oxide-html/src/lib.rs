//! HTML5 parsing.
//!
//! [`parse`] runs a byte-oriented [`tokenizer`] (data, RCDATA, RAWTEXT, script data,
//! tags, attributes, comments, doctype, character references) into a [`tree_builder`]
//! that follows the standard, error recovery included, as real pages depend on it.
//! The result is an arena [`Document`] with interned names.

pub mod checked;
pub mod diff;
pub mod dom;
mod entities;
pub mod form;
mod mutate;
pub mod shadow;
pub mod sheets;
pub mod svg_names;
pub mod tokenizer;
pub mod tree_builder;

pub use dom::{Atom, Attr, Document, ElementData, Node, NodeData, NodeId};
pub use form::FormState;
pub use mutate::is_void;
pub use shadow::DECLARED_SHADOW;

/// Parses a complete HTML document.
pub fn parse(input: &str) -> Document {
    tree_builder::TreeBuilder::new().run(tokenizer::Tokenizer::new(input))
}
