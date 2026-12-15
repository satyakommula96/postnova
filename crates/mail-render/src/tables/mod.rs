// SPDX-License-Identifier: GPL-3.0-only

//! Fix-ups for email tables where Blitz's table layout differs from a browser's.

use super::*;

mod borders;
mod cells;
mod columns;
mod widths;
mod words;

pub(crate) use {borders::*, cells::*, columns::*, widths::*, words::*};

/// Blitz keeps the table data (column grid, collapsed borders) of an
/// element laid out as a table once, even after it becomes a block, and
/// paints its collapsed borders from it: with `border-collapse: collapse`,
/// every row of a stacked table got the first cell's lines. Elements that
/// are no longer table roots lose that data. Returns how many did.
pub(crate) fn forget_former_tables(doc: &mut BaseDocument) -> usize {
    use blitz_dom::node::SpecialElementData;
    let stale: Vec<blitz_traits::node_id::NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, node)| {
            !node.flags.is_table_root()
                && node
                    .element_data()
                    .is_some_and(|el| matches!(el.special_data, SpecialElementData::TableRoot(_)))
        })
        .map(|(id, _)| id)
        .collect();
    for &id in &stale {
        if let Some(el) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()) {
            el.special_data = SpecialElementData::None;
        }
    }
    stale.len()
}

/// A table's own cells (not those of tables inside it), each with its
/// row, and how far they reach past the table's box: Blitz lets columns
/// that need more room run past it without counting them in its scroll
/// width.
pub(crate) fn table_cells(
    doc: &BaseDocument,
    table: blitz_traits::node_id::NodeId,
) -> (
    Vec<(blitz_traits::node_id::NodeId, blitz_traits::node_id::NodeId)>,
    f32,
) {
    use blitz_traits::node_id::NodeId;
    let Some(node) = doc.get_node(table) else {
        return (Vec::new(), 0.0);
    };
    let tag = |id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let mut cells = Vec::new();
    let mut right = f32::MIN;
    let mut stack: Vec<(NodeId, Option<NodeId>)> =
        node.children.iter().map(|&c| (c, None)).collect();
    while let Some((id, row)) = stack.pop() {
        match tag(id).as_deref() {
            Some("table") | None => {}
            Some("td" | "th") => {
                if let Some(n) = doc.get_node(id) {
                    right =
                        right.max(n.absolute_position(0.0, 0.0).x + n.final_layout().size.width);
                }
                if let Some(row) = row {
                    cells.push((row, id));
                }
            }
            Some(t) => {
                let row = if t == "tr" { Some(id) } else { row };
                if let Some(n) = doc.get_node(id) {
                    stack.extend(n.children.iter().map(|&c| (c, row)));
                }
            }
        }
    }
    let edge = node.absolute_position(0.0, 0.0).x + node.final_layout().size.width;
    let over = if cells.is_empty() { 0.0 } else { right - edge };
    (cells, over)
}

/// The width an element asks for in its style or `width` attribute.
fn asked_width(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> Option<String> {
    let el = doc.get_node(id)?.element_data()?;
    let style = el.attr(blitz_dom::local_name!("style")).unwrap_or("");
    style
        .split(';')
        .filter_map(|decl| {
            let (prop, value) = decl.split_once(':')?;
            prop.trim().eq_ignore_ascii_case("width").then(|| {
                value
                    .trim()
                    .trim_end_matches("!important")
                    .trim()
                    .to_owned()
            })
        })
        .next_back()
        .or_else(|| {
            el.attr(blitz_dom::local_name!("width"))
                .map(|v| v.trim().to_owned())
        })
}

/// A width in CSS pixels (`640`, `640px`), if `value` is one.
fn fixed_px(value: &str) -> Option<f32> {
    let v = value.to_ascii_lowercase();
    let number = v.strip_suffix("px").unwrap_or(&v).trim();
    number.parse::<f32>().ok().filter(|&n| n > 0.0)
}

/// A width in CSS pixels from any absolute length: Outlook writes widths
/// in inches and points (`6.25in`, `480pt`).
fn absolute_px(value: &str) -> Option<f32> {
    let v = value.trim().to_ascii_lowercase();
    let (number, per) = [
        ("px", 1.0),
        ("pt", 96.0 / 72.0),
        ("pc", 16.0),
        ("in", 96.0),
        ("cm", 96.0 / 2.54),
        ("mm", 96.0 / 25.4),
    ]
    .into_iter()
    .find_map(|(unit, per)| v.strip_suffix(unit).map(|n| (n, per)))
    .unwrap_or((v.as_str(), 1.0));
    number
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|&n| n > 0.0)
        .map(|n| n * per)
}

/// Whether a node holds a table, at any depth.
fn holds_table(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> bool {
    doc.get_node(id).is_some_and(|n| {
        n.children.iter().any(|&c| {
            doc.get_node(c)
                .and_then(|n| n.element_data())
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
                || holds_table(doc, c)
        })
    })
}

/// Whether the element holds a table that asks for a fixed width
/// (`<table width="480">`, `width:6.25in`); tables that take the room they are given
/// (`width="100%"`, or none) do not count.
fn holds_fixed_table(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> bool {
    doc.get_node(id).is_some_and(|n| {
        n.children.iter().any(|&c| {
            doc.get_node(c)
                .and_then(|n| n.element_data())
                .is_some_and(|el| {
                    AsRef::<str>::as_ref(&el.name.local) == "table"
                        && asked_width(doc, c).is_some_and(|w| absolute_px(&w).is_some())
                })
                || holds_fixed_table(doc, c)
        })
    })
}

/// The element's own `style` attribute, without its last `;`.
fn own_style(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> String {
    doc.get_node(id)
        .and_then(|n| n.element_data())
        .and_then(|el| el.attr(blitz_dom::local_name!("style")))
        .unwrap_or("")
        .trim()
        .trim_end_matches(';')
        .to_owned()
}

/// Sets each element's `style` attribute.
fn set_styles(doc: &mut BaseDocument, targets: &[(blitz_traits::node_id::NodeId, String)]) {
    let mut mutator = doc.mutate();
    for (id, css) in targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
}
