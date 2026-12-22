//! HTML5 parsing.
//!
//! [`parse`] runs a byte-oriented [`tokenizer`] (data, RCDATA, RAWTEXT, script data,
//! tags, attributes, comments, doctype, character references) into a [`tree_builder`]
//! that implements the error-recovery behaviour real pages depend on: implied
//! `html`/`head`/`body`, auto-closing `p`/`li`/`dd`/`dt`/`option`/headings, implied
//! table sections, void elements and the "any other end tag" recovery for misnesting.
//! The result is an arena [`Document`] with interned names.
//!
//! Not yet: the adoption agency algorithm, active-formatting reconstruction, foster
//! parenting and full foreign-content rules (SVG/MathML are parsed as plain elements).

pub mod checked;
pub mod dom;
mod entities;
pub mod form;
mod mutate;
pub mod shadow;
pub mod sheets;
pub mod tokenizer;
pub mod tree_builder;

pub use dom::{Atom, Attr, Document, ElementData, Node, NodeData, NodeId};
pub use form::FormState;

/// Parses a complete HTML document.
pub fn parse(input: &str) -> Document {
    tree_builder::TreeBuilder::new().run(tokenizer::Tokenizer::new(input))
}
