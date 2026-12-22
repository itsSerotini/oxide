//! What scripts did to the document's stylesheets through the CSSOM: `<style>` elements
//! whose rules were changed (`insertRule`), and constructed sheets adopted by the document
//! or a shadow root. It travels with the document, so whoever styles a snapshot sees it.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use crate::{Document, NodeId};

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ScriptSheets {
    /// `<style>` element → (its text content when its rules were changed, the rules now).
    /// Changing the text afterwards makes a new sheet, as in browsers.
    texts: HashMap<NodeId, (Arc<str>, Arc<str>)>,
    /// `new CSSStyleSheet()`s, by the runtime's id for them.
    constructed: HashMap<u32, Arc<str>>,
    /// Document or shadow root → its `adoptedStyleSheets`.
    adopted: HashMap<NodeId, Vec<u32>>,
}

impl Document {
    /// The CSS a `<style>` element holds: its text, or what scripts made of its rules.
    pub fn style_text(&self, style: NodeId) -> Cow<'_, str> {
        let text = self.text_content(style);
        match self.script_sheets.texts.get(&style) {
            Some((source, now)) if **source == *text => Cow::Borrowed(&**now),
            _ => Cow::Owned(text),
        }
    }

    /// The rules scripts gave a `<link>`'s stylesheet in place of the loaded ones.
    pub fn changed_sheet(&self, link: NodeId) -> Option<&str> {
        self.script_sheets.texts.get(&link).map(|(_, now)| &**now)
    }

    /// Drops what scripts made of a sheet (its `<link>` loads another one).
    pub fn forget_sheet(&mut self, owner: NodeId) {
        if self.script_sheets.texts.contains_key(&owner) {
            Arc::make_mut(&mut self.script_sheets).texts.remove(&owner);
        }
    }

    /// Replaces the rules of a `<style>` (or `<link>`) without touching its text.
    pub fn set_style_text(&mut self, style: NodeId, css: &str) {
        let source = Arc::from(self.text_content(style));
        Arc::make_mut(&mut self.script_sheets).texts.insert(style, (source, Arc::from(css)));
    }

    /// Creates or changes the constructed stylesheet `id`.
    pub fn set_constructed_sheet(&mut self, id: u32, css: &str) {
        Arc::make_mut(&mut self.script_sheets).constructed.insert(id, Arc::from(css));
    }

    /// `root.adoptedStyleSheets = sheets` (`root`: the document or a shadow root).
    pub fn set_adopted_sheets(&mut self, root: NodeId, sheets: Vec<u32>) {
        let s = Arc::make_mut(&mut self.script_sheets);
        if sheets.is_empty() {
            s.adopted.remove(&root);
        } else {
            s.adopted.insert(root, sheets);
        }
    }

    /// The CSS of the sheets `root` adopted, in order.
    pub fn adopted_sheets(&self, root: NodeId) -> impl Iterator<Item = &Arc<str>> {
        let s = &self.script_sheets;
        s.adopted.get(&root).into_iter().flatten().filter_map(|id| s.constructed.get(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_rules_last_until_the_text_changes() {
        let mut d = crate::parse("<style>a{}</style>");
        let s = d.find_element("style").unwrap();
        assert_eq!(d.style_text(s), "a{}");
        d.set_style_text(s, "a{} b{}");
        assert_eq!(d.style_text(s), "a{} b{}");
        d.set_text_content(s, "c{}");
        assert_eq!(d.style_text(s), "c{}");
    }

    #[test]
    fn adopted_sheets_follow_changes() {
        let mut d = Document::new();
        d.set_constructed_sheet(1, "a{}");
        d.set_constructed_sheet(2, "b{}");
        // Unknown ids (a document from a renderer is untrusted) name nothing.
        d.set_adopted_sheets(Document::ROOT, vec![2, 9, 1]);
        d.set_constructed_sheet(1, "c{}");
        let texts: Vec<&str> = d.adopted_sheets(Document::ROOT).map(|s| &**s).collect();
        assert_eq!(texts, ["b{}", "c{}"]);
    }
}
