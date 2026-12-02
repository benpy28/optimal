//! A WPT test page as an element tree, for the cascade tests: its
//! `<style>` texts and elements, parsed by optimal-html.

#![allow(dead_code)]

use super::tree::Tree;
use optimal_dom::{Document, NodeData, NodeId};
use optimal_html::tree_builder::{ParseOptions, parse_document};
use optimal_selectors::{MatchContext, Namespaces, Scope, matches, parse_selector};

/// A page: its `<style>` texts in tree order, and its elements.
pub struct Page {
    pub styles: Vec<String>,
    pub tree: Tree,
}

pub fn page(html: &str) -> Page {
    let parsed = parse_document(html, ParseOptions::default());
    let doc = &parsed.document;
    let root = doc
        .children(Document::ROOT)
        .find(|&c| matches!(doc.data(c), NodeData::Element(_)))
        .expect("a root element");
    let mut tree = Tree::new(true, "html");
    let mut styles = Vec::new();
    copy(doc, root, 0, &mut tree, &mut styles, true);
    Page { styles, tree }
}

fn copy(
    doc: &Document,
    from: NodeId,
    to: usize,
    t: &mut Tree,
    styles: &mut Vec<String>,
    root: bool,
) {
    let NodeData::Element(e) = doc.data(from) else {
        unreachable!()
    };
    let attrs: Vec<(String, String)> = e
        .attributes
        .iter()
        .map(|a| {
            (
                doc.name_text(a.local).to_string_lossy(),
                a.value.as_wtf8().to_string_lossy(),
            )
        })
        .collect();
    let local = doc.name_text(e.local).to_string_lossy();
    let me = if root {
        t.nodes[0].attrs = attrs;
        0
    } else {
        let a: Vec<(&str, &str)> = attrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        t.add(to, e.namespace.url(), &local, &a)
    };
    if local == "style" {
        let text: String = doc
            .children(from)
            .filter_map(|c| match doc.data(c) {
                NodeData::Text(s) => Some(s.as_wtf8().to_string_lossy()),
                _ => None,
            })
            .collect();
        styles.push(text);
    }
    for c in doc.children(from) {
        if matches!(doc.data(c), NodeData::Element(_)) {
            copy(doc, c, me, t, styles, false);
        }
    }
}

/// The elements matching `selector`, in tree order.
pub fn select(t: &Tree, selector: &str) -> Vec<usize> {
    let list = parse_selector(selector, &Namespaces::new()).expect("selector");
    let cx = MatchContext {
        scope: Scope::None,
        quirks: false,
        nesting: &[],
    };
    (0..t.nodes.len())
        .filter(|&i| matches(&list, &t.el(i), &cx))
        .collect()
}
