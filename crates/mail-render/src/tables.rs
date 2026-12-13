// SPDX-License-Identifier: GPL-3.0-only

//! Fix-ups for email tables where Blitz's table layout differs from a browser's.

use super::*;

/// Responsive emails stack their columns on narrow screens by making table
/// cells blocks (`@media (max-width:660px) { .stack .column {
/// display:block } }`). A browser wraps such cells in an anonymous cell,
/// so they stack; Blitz lays them out at no height, and the email, its
/// sections all in such cells, comes out empty. The tables holding them
/// become blocks throughout (row groups, rows and their other visible
/// cells too), so the columns stack as they would on a phone. Returns how
/// many elements changed.
pub(crate) fn stack_block_cells(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use style::values::specified::box_::Display;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let display = |doc: &BaseDocument, id: NodeId| -> Option<Display> {
        Some(doc.get_node(id)?.primary_styles()?.get_box().display)
    };
    let table_of = |doc: &BaseDocument, row: NodeId| -> Option<NodeId> {
        let mut up = doc.get_node(row).and_then(|n| n.parent);
        while let Some(p) = up {
            if tag(doc, p).as_deref() == Some("table") {
                return Some(p);
            }
            up = doc.get_node(p).and_then(|n| n.parent);
        }
        None
    };
    // A browser wraps a row's cells that are no longer cells, each run of
    // them, in one anonymous cell. A row of such cells only (two or more)
    // so stacks them, and its table becomes blocks; a lone one, or one
    // beside real cells, keeps to its column and becomes a cell again.
    let mut tables: Vec<NodeId> = Vec::new();
    let mut cells_again: Vec<(NodeId, NodeId)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        if !matches!(tag(doc, id).as_deref(), Some("td" | "th")) {
            continue;
        }
        let Some(shown) = display(doc, id) else {
            continue;
        };
        if shown == Display::TableCell || shown == Display::None {
            continue;
        }
        let Some(row) = node
            .parent
            .filter(|&p| tag(doc, p).as_deref() == Some("tr"))
        else {
            continue;
        };
        let Some(table) = table_of(doc, row) else {
            continue;
        };
        let siblings: Vec<Display> = doc
            .get_node(row)
            .map(|r| {
                r.children
                    .iter()
                    .filter(|&&c| matches!(tag(doc, c).as_deref(), Some("td" | "th")))
                    .filter_map(|&c| display(doc, c))
                    .filter(|&d| d != Display::None)
                    .collect()
            })
            .unwrap_or_default();
        if siblings.len() >= 2 && !siblings.contains(&Display::TableCell) {
            if !tables.contains(&table) {
                tables.push(table);
            }
        } else {
            cells_again.push((id, table));
        }
    }
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables.iter().copied() {
        // The table and its own row groups, rows and cells (not those of
        // tables inside it), unless hidden.
        let mut stack = vec![table];
        while let Some(id) = stack.pop() {
            let Some(t) = tag(doc, id) else { continue };
            let own = id == table
                || matches!(t.as_str(), "thead" | "tbody" | "tfoot" | "tr" | "td" | "th");
            if !own || display(doc, id) == Some(Display::None) {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            // In a table a row's or cell's height is only its least
            // height; a block would keep it and let what is taller spill
            // over what follows (mobile rules like `tr { height: 14px }`).
            let least = (id != table)
                .then(|| doc.get_node(id)?.primary_styles())
                .flatten()
                .and_then(|s| match s.get_position().height.clone() {
                    style::values::computed::Size::LengthPercentage(lp) => {
                        lp.0.to_length().map(|l| l.px())
                    }
                    _ => None,
                })
                .map(|px| format!(";height:auto !important;min-height:{px}px !important"))
                .unwrap_or_default();
            targets.push((id, format!("{style};display:block !important{least}")));
            if !matches!(t.as_str(), "td" | "th")
                && let Some(n) = doc.get_node(id)
            {
                stack.extend(n.children.iter().copied());
            }
        }
    }
    // Cells of a stacked table are blocks like the rest of it.
    for (id, table) in cells_again {
        if tables.contains(&table) {
            continue;
        }
        let style = doc
            .get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        // A block centred by its margins (`display: block; width: 580px;
        // margin: 0 auto`, as GitHub's mail does beside an empty cell):
        // its anonymous cell takes the row's room and the block sits in
        // the middle of it. As a cell of 580px, the empty cell took the
        // room instead and pushed it to the right; as a cell of its own
        // width it takes the room, and what it holds centres itself.
        let centred = doc
            .get_node(id)
            .and_then(|n| n.primary_styles())
            .is_some_and(|s| {
                let m = s.get_margin();
                m.margin_left.is_auto() && m.margin_right.is_auto()
            });
        let own_width = if centred {
            ";width:auto !important;max-width:none !important"
        } else {
            ""
        };
        targets.push((
            id,
            format!("{style};display:table-cell !important{own_width}"),
        ));
        // Beside it, cells with nothing in them and no width get none of
        // the room, as in a browser (which shares a table's spare width by
        // content); Blitz gives them a good part of it.
        if centred {
            let row = doc.get_node(id).and_then(|n| n.parent);
            let siblings = row
                .and_then(|r| doc.get_node(r))
                .map(|r| r.children.to_vec())
                .unwrap_or_default();
            for sibling in siblings {
                if sibling == id
                    || !matches!(tag(doc, sibling).as_deref(), Some("td" | "th"))
                    || asked_width(doc, sibling).is_some()
                {
                    continue;
                }
                let Some(node) = doc.get_node(sibling) else {
                    continue;
                };
                let empty = node.children.iter().all(|&c| {
                    doc.get_node(c)
                        .is_some_and(|c| c.is_text_node() && c.text_content().trim().is_empty())
                });
                if empty {
                    let style = own_style(doc, sibling);
                    targets.push((sibling, format!("{style};width:0 !important")));
                }
            }
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "stacked tables with block cells");
    targets.len()
}

/// In a browser a table cell's height is only its least height: taller
/// content makes it taller. Blitz keeps it, and the content spills
/// over what follows (Outlook newsletters give their text cells a fixed
/// `height: 324.8pt`). Where the content is taller, such heights become
/// least heights. Returns how many elements changed.
pub(crate) fn cell_heights_as_least(doc: &mut BaseDocument) -> usize {
    use style::values::specified::box_::{Display, DisplayInside};
    let mut targets: Vec<(blitz_traits::node_id::NodeId, String)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        let Some(styles) = node.primary_styles() else {
            continue;
        };
        let display = styles.get_box().display;
        // Cells only: Blitz places a row's cells relative to the table, so
        // a row's own box says nothing about what overflows it.
        let cell = display == Display::TableCell || display.inside() == DisplayInside::TableCell;
        if !cell {
            continue;
        }
        let Some(px) = (match styles.get_position().height.clone() {
            style::values::computed::Size::LengthPercentage(lp) => lp.0.to_length().map(|l| l.px()),
            _ => None,
        }) else {
            continue;
        };
        if px <= 0.0 {
            continue;
        }
        // Only where the content is taller: elsewhere the height is right
        // as it is (empty spacer rows keep theirs).
        let layout = node.final_layout();
        let bottom = node
            .children
            .iter()
            .filter_map(|&c| doc.get_node(c))
            .filter(|c| c.is_element() || c.is_anonymous())
            .map(|c| {
                let l = c.final_layout();
                l.location.y + l.size.height
            })
            .fold(layout.scrollable_overflow_rect.rect().bottom, f32::max);
        if bottom <= layout.size.height + 1.0 {
            continue;
        }
        let style = node
            .element_data()
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        targets.push((
            id,
            format!("{style};height:auto !important;min-height:{px}px !important"),
        ));
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "table heights made least heights");
    targets.len()
}

/// A cell spanning columns (`colspan="2"`) with a width, in a table whose
/// single cells set their columns' widths too: a browser spreads the
/// spanning cell's width over its columns, which the cells below already
/// fill. Blitz gives the whole width to its first column and adds the
/// others', so the table comes out far wider than it asks (Outlook's
/// two-row "Register now" buttons). Such cells let their width go.
/// Returns how many did.
pub(crate) fn spanning_cells_follow_columns(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let span = |doc: &BaseDocument, id: NodeId| -> u32 {
        doc.get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|el| el.attr(blitz_dom::local_name!("colspan")))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1)
    };
    // The table a cell belongs to.
    let table_of = |doc: &BaseDocument, cell: NodeId| -> Option<NodeId> {
        let mut up = doc.get_node(cell)?.parent;
        while let Some(p) = up {
            if tag(doc, p).as_deref() == Some("table") {
                return Some(p);
            }
            up = doc.get_node(p)?.parent;
        }
        None
    };
    let mut sized_columns: std::collections::HashSet<NodeId> = std::collections::HashSet::new();
    let mut spanning: Vec<(NodeId, NodeId)> = Vec::new();
    for (id, _) in doc.tree().iter() {
        if !matches!(tag(doc, id).as_deref(), Some("td" | "th")) {
            continue;
        }
        if asked_width(doc, id).and_then(|w| absolute_px(&w)).is_none() {
            continue;
        }
        let Some(table) = table_of(doc, id) else {
            continue;
        };
        if span(doc, id) > 1 {
            spanning.push((id, table));
        } else {
            sized_columns.insert(table);
        }
    }
    let targets: Vec<(NodeId, String)> = spanning
        .into_iter()
        .filter(|(_, table)| sized_columns.contains(table))
        .map(|(id, _)| {
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            (id, format!("{style};width:auto !important"))
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "spanning cells follow their columns");
    targets.len()
}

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

/// Tables still wider than their box once asked column widths gave way:
/// their content needs more room than there is (seven columns of words
/// that cannot break). A browser would let them run past their card or
/// scroll them; here the cells' side padding shrinks, all by the same
/// share and not below [`MIN_CELL_PADDING`], just enough to fit. Tables
/// that would not fit even then are left as they are (they scroll
/// sideways): cramped and still too wide is the worst of both. Returns how
/// many cells changed.
pub(crate) fn squeeze_cell_padding(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, n)| {
            n.element_data()
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
                && !n.primary_styles().is_some_and(|s| {
                    s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
                })
        })
        .map(|(id, _)| id)
        .collect();
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables {
        let (cells, over) = table_cells(doc, table);
        if over <= 1.0 {
            continue;
        }
        let padding = |id: NodeId| {
            doc.get_node(id).map_or((0.0, 0.0), |n| {
                let p = n.final_layout().padding;
                (p.left, p.right)
            })
        };
        // The row with the most padding that can give way sets the share.
        let spare = |row: NodeId| -> f32 {
            cells
                .iter()
                .filter(|c| c.0 == row)
                .map(|&(_, id)| {
                    let (l, r) = padding(id);
                    (l - MIN_CELL_PADDING).max(0.0) + (r - MIN_CELL_PADDING).max(0.0)
                })
                .sum()
        };
        let most = cells
            .iter()
            .map(|&(row, _)| spare(row))
            .fold(0.0f32, f32::max);
        if most < over + 1.0 {
            continue;
        }
        let keep = ((most - over - 1.0) / most).clamp(0.0, 1.0);
        for &(_, id) in &cells {
            let (l, r) = padding(id);
            let shrink = |p: f32| {
                if p <= MIN_CELL_PADDING {
                    p
                } else {
                    (MIN_CELL_PADDING + (p - MIN_CELL_PADDING) * keep).floor()
                }
            };
            let (nl, nr) = (shrink(l), shrink(r));
            if nl >= l - 0.5 && nr >= r - 0.5 {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            targets.push((
                id,
                format!("{style};padding-left:{nl}px !important;padding-right:{nr}px !important"),
            ));
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(
        count = targets.len(),
        "squeezed padding of overflowing tables"
    );
    targets.len()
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

/// In a browser a table's width is the least it may have: a fixed-width
/// table holding something wider that cannot shrink (a fixed-width table,
/// an image) grows to fit it. Blitz keeps the width, and what is inside
/// runs past the table's background (Outlook newsletters: a 480pt text
/// table in a padded cell of a 6.25in card). Such tables grow when the
/// box holding them has room for it; otherwise [`fit_nested_fixed_tables`] fits what
/// is inside to them. Returns how many grew.
pub(crate) fn grow_fixed_tables_to_content(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    let scale = doc.viewport().scale();
    let pane = doc.viewport().window_size.0 as f32 / scale;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        if tag(doc, id).as_deref() != Some("table") {
            continue;
        }
        let Some(width) = asked_width(doc, id).and_then(|w| absolute_px(&w)) else {
            continue;
        };
        let left = node.absolute_position(0.0, 0.0).x;
        // The widest thing inside that cannot shrink, with what lies
        // around it.
        let mut needed: f32 = 0.0;
        let mut stack: Vec<NodeId> = node.children.to_vec();
        while let Some(c) = stack.pop() {
            let Some(child) = doc.get_node(c) else {
                continue;
            };
            stack.extend(child.children.iter().copied());
            let hard = match tag(doc, c).as_deref() {
                Some("img") => true,
                Some("table") => asked_width(doc, c).and_then(|w| absolute_px(&w)).is_some(),
                _ => false,
            };
            if !hard {
                continue;
            }
            let asked = asked_width(doc, c)
                .and_then(|w| absolute_px(&w))
                .unwrap_or(child.final_layout().size.width);
            // The padding, borders and margins between it and this table,
            // both sides. Not its position: a centred table sits further in
            // as this one grows, and would make it grow again.
            let mut around = {
                let m = child.final_layout().margin;
                m.left.max(0.0) + m.right.max(0.0)
            };
            let mut up = child.parent;
            while let Some(p) = up {
                let Some(n) = doc.get_node(p) else { break };
                let l = n.final_layout();
                around += l.padding.left + l.padding.right + l.border.left + l.border.right;
                if p == id {
                    break;
                }
                up = n.parent;
            }
            needed = needed.max(asked + around);
        }
        // Only as far as the content box around it allows (a card in a
        // quote stays inside the quote), and never past the pane's right
        // edge. Measured from that box's edge: centring is room too.
        // Tables around it grow first, then this one on another go.
        let room = node
            .parent
            .and_then(|p| doc.get_node(p))
            .map(|p| {
                let l = p.final_layout();
                let start = p.absolute_position(0.0, 0.0).x + l.padding.left + l.border.left;
                l.content_box_width().min(pane - start)
            })
            .unwrap_or(pane - left);
        if needed > width + 1.0 && needed <= room + 1.0 {
            let style = node
                .element_data()
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            targets.push((id, format!("{style};width:{needed}px !important")));
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "fixed tables grown to their content");
    targets.len()
}

/// Fixed-width tables inside another fixed-width table with less room than
/// they ask for: a template that nests a whole 640px email in a padded
/// cell of its 640px card. A browser lets the card grow past its width and
/// the page scroll; these templates' own mobile styles make such tables
/// `width: 100%`, which is done here too. Outermost tables keep their
/// width (a wide layout gets its natural width). Returns how many changed.
pub(crate) fn fit_nested_fixed_tables(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    let is_table = |doc: &BaseDocument, id: NodeId| {
        doc.get_node(id)
            .and_then(|n| n.element_data())
            .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
    };
    let targets: Vec<(NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            if !is_table(doc, id) {
                return None;
            }
            let width = asked_width(doc, id).and_then(|w| fixed_px(&w))?;
            // The nearest table around it that asks for a fixed width.
            let mut up = node.parent;
            let (outer, outer_width) = loop {
                let p = up?;
                if is_table(doc, p)
                    && let Some(w) = asked_width(doc, p).and_then(|w| fixed_px(&w))
                {
                    break (doc.get_node(p)?, w);
                }
                up = doc.get_node(p)?.parent;
            };
            // Its room there: the outer table's width less the inset on
            // the left, taken on the right too.
            let inset = node.absolute_position(0.0, 0.0).x - outer.absolute_position(0.0, 0.0).x;
            let room = outer_width - 2.0 * inset.max(0.0);
            (width > room + 1.0).then(|| {
                let style = node
                    .element_data()?
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                Some((id, format!("{style};width:100% !important")))
            })?
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// Tables wider than the box holding them, where cells ask for fixed
/// widths (`<th style="width:80px">`). A browser keeps those widths and
/// scrolls the table inside its `overflow-x: auto` wrapper, or lets it run
/// past its card; a painted page can do neither well, so the widest of
/// those widths shrink, down to a common width but never below what their
/// content needs, until the table fits. Tables
/// that set their own fixed width, or `table-layout: fixed`, are left
/// alone. Returns how many cells changed.
pub(crate) fn relax_overflowing_columns(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let is_fixed = |v: &str| {
        let v = v.to_ascii_lowercase();
        let number = v.strip_suffix("px").unwrap_or(&v).trim();
        number.parse::<f32>().is_ok_and(|n| n > 0.0)
    };

    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(id, _)| tag(doc, *id).as_deref() == Some("table"))
        .map(|(id, _)| id)
        .collect();
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables {
        let Some(node) = doc.get_node(table) else {
            continue;
        };
        if asked_width(doc, table).is_some_and(|w| is_fixed(&w))
            || node.primary_styles().is_some_and(|s| {
                s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
            })
        {
            continue;
        }
        // This table's own cells that ask for a fixed width, by row.
        let (own, over) = table_cells(doc, table);
        // Each with the narrowest its content allows (its longest word, its
        // pictures), below which it never goes.
        let cells: Vec<(NodeId, NodeId, f32, f32)> = own
            .into_iter()
            .filter_map(|(row, id)| {
                let w = asked_width(doc, id).filter(|w| is_fixed(w))?;
                let w = w.to_ascii_lowercase();
                let px = w
                    .strip_suffix("px")
                    .unwrap_or(&w)
                    .trim()
                    .parse::<f32>()
                    .ok()?;
                let edges = doc.get_node(id).map_or(0.0, |n| {
                    let l = n.final_layout();
                    l.padding.left + l.padding.right + l.border.left + l.border.right
                });
                let least = cell_content_widths(doc, id).map_or(0.0, |(lo, _)| lo - edges);
                Some((row, id, px, least.clamp(0.0, px)))
            })
            .collect();
        // The row asking for the most sets the columns. The widest asks
        // give way first, down to a common width, until the overflow is
        // gone: narrow columns (a count, a date) keep theirs.
        let mut widths: Vec<(f32, f32)> = Vec::new();
        for &(row, ..) in &cells {
            let w: Vec<(f32, f32)> = cells
                .iter()
                .filter(|c| c.0 == row)
                .map(|c| (c.2, c.3))
                .collect();
            if w.iter().map(|w| w.0).sum::<f32>() > widths.iter().map(|w| w.0).sum::<f32>() {
                widths = w;
            }
        }
        if widths.is_empty() || over <= 1.0 {
            continue;
        }
        // When even their content's narrowest is too wide, the content
        // must break somewhere: each column keeps a like share of it.
        let (sum, sum_least) = widths
            .iter()
            .fold((0.0, 0.0), |(a, b), (w, least)| (a + w, b + least));
        let keep = if sum_least > 0.0 {
            ((sum - over - 1.0) / sum_least).clamp(0.0, 1.0)
        } else {
            1.0
        };
        for w in &mut widths {
            w.1 *= keep;
        }
        let cut = |level: f32| {
            widths
                .iter()
                .map(|(w, least)| (w - level.max(*least)).max(0.0))
                .sum::<f32>()
        };
        let (mut low, mut high) = (0.0f32, widths.iter().map(|w| w.0).fold(0.0, f32::max));
        for _ in 0..24 {
            let mid = (low + high) / 2.0;
            if cut(mid) > over + 1.0 {
                low = mid;
            } else {
                high = mid;
            }
        }
        let level = low.floor();
        for (_, id, px, least) in cells {
            let level = level.max((least * keep).ceil());
            if px <= level {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            let css = if level >= 1.0 {
                format!("{style};width:{level}px !important")
            } else {
                format!("{style};width:auto !important")
            };
            targets.push((id, css));
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(
        count = targets.len(),
        "relaxed column widths of overflowing tables"
    );
    targets.len()
}

/// Browsers treat a table cell's percentage width as including its padding
/// (`width: 25%` columns add up to the table width); Blitz adds the padding
/// on top, so a row of percentage columns overflows its table. Such cells
/// get `box-sizing: border-box`. Returns how many changed.
pub(crate) fn percent_cells_border_box(doc: &mut BaseDocument) -> usize {
    let is_percent = |v: &str| {
        let v = v.trim().trim_end_matches("!important").trim();
        v.ends_with('%') && v[..v.len() - 1].trim().parse::<f32>().is_ok()
    };
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let tag: &str = el.name.local.as_ref();
            if tag != "td" && tag != "th" {
                return None;
            }
            let style = el.attr(blitz_dom::local_name!("style")).unwrap_or("");
            let width_in_style = style.split(';').find_map(|decl| {
                let (prop, value) = decl.split_once(':')?;
                (prop.trim().eq_ignore_ascii_case("width")).then_some(value)
            });
            let percent = match width_in_style {
                Some(value) => is_percent(value),
                None => el
                    .attr(blitz_dom::local_name!("width"))
                    .is_some_and(is_percent),
            };
            percent.then(|| {
                let style = style.trim().trim_end_matches(';');
                (id, format!("{style};box-sizing:border-box"))
            })
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// A zero-width space: a place a line may break, drawing nothing.
pub(crate) const BREAK: char = '\u{200B}';

/// `text` with places to break after the `_`, `.` and `/` of its words
/// of at least `min` characters (`release_functional_gke`, a path, a
/// dotted name), as a browser lets URLs and code wrap; `None` when none
/// were added. Not inside numbers, and after a run (`__`) only once. With
/// `camel`, also between the parts of camelCase names
/// (`DPRegression·Operator`, `DP·Regression`).
pub(crate) fn with_break_points(text: &str, min: usize, camel: bool) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 16);
    let mut changed = false;
    for word in text.split_inclusive(char::is_whitespace) {
        if word.trim_end().chars().count() < min {
            out.push_str(word);
            continue;
        }
        let chars: Vec<char> = word.chars().collect();
        for (j, &c) in chars.iter().enumerate() {
            out.push(c);
            let next = chars.get(j + 1).copied();
            let Some(next) = next.filter(|n| !n.is_whitespace() && *n != BREAK) else {
                continue;
            };
            // Not inside a number (`6.6155E9`, `19.548`).
            let in_number =
                c == '.' && next.is_ascii_digit() && j > 0 && chars[j - 1].is_ascii_digit();
            // A lower-case letter then a capital, or the last capital of
            // a run before lower-case letters.
            let camel_case = camel
                && next.is_uppercase()
                && (c.is_lowercase()
                    || (c.is_uppercase()
                        && j > 0
                        && chars[j - 1].is_uppercase()
                        && chars.get(j + 2).is_some_and(|n| n.is_lowercase())));
            if (matches!(c, '_' | '/' | '.') && next != c && !in_number) || camel_case {
                out.push(BREAK);
                changed = true;
            }
        }
    }
    changed.then_some(out)
}

/// The text nodes under `id` that are shown (not those of `<style>` or
/// `<script>`).
fn shown_text_nodes(
    doc: &BaseDocument,
    id: blitz_traits::node_id::NodeId,
) -> Vec<blitz_traits::node_id::NodeId> {
    let mut found = Vec::new();
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        if node.text_data().is_some() {
            found.push(id);
        } else if !node.element_data().is_some_and(|el| {
            matches!(
                AsRef::<str>::as_ref(&el.name.local),
                "style" | "script" | "title"
            )
        }) {
            stack.extend(node.children.iter().copied());
        }
    }
    found
}

/// Gives the text nodes under `id` places to break in their words of at
/// least `min` characters (see [`with_break_points`]). Returns how many
/// changed.
fn add_break_points(
    doc: &mut BaseDocument,
    id: blitz_traits::node_id::NodeId,
    min: usize,
    camel: bool,
) -> usize {
    let changes: Vec<_> = shown_text_nodes(doc, id)
        .into_iter()
        .filter_map(|t| {
            let text = &doc.get_node(t)?.text_data()?.content;
            Some((t, with_break_points(text, min, camel)?))
        })
        .collect();
    let mut mutator = doc.mutate();
    for (t, text) in &changes {
        mutator.set_node_text(*t, text);
    }
    drop(mutator);
    changes.len()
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

/// Table cells holding a very long word (a path, a hash). Its `_`, `.` and
/// `/` become places to break; if a piece is still too long, the cell lets
/// words break anywhere. In a browser such a table would scroll sideways
/// inside its box; a painted page cannot scroll there, so the word wraps
/// instead. Only those cells: letting every cell break anywhere makes
/// Blitz squeeze some columns down to a letter. Returns how many cells
/// changed.
pub(crate) fn break_long_words_in_cells(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    let too_long = |text: &str| {
        text.split(|c: char| c.is_whitespace() || c == '-' || c == BREAK)
            .any(|word| word.chars().count() > LONG_WORD)
    };
    // Innermost cells only: the style is inherited, and a layout cell
    // holding a whole nested table would pass it on to it.
    let cells: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(id, node)| {
            node.element_data()
                .is_some_and(|el| matches!(AsRef::<str>::as_ref(&el.name.local), "td" | "th"))
                && !holds_table(doc, *id)
                && too_long(&node.text_content())
        })
        .map(|(id, _)| id)
        .collect();
    let mut changed = 0;
    for id in cells {
        add_break_points(doc, id, LONG_WORD + 1, false);
        changed += 1;
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        if !too_long(&node.text_content()) {
            continue;
        }
        let style = node
            .element_data()
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(id, name, &format!("{style};overflow-wrap:anywhere"));
    }
    changed
}

/// Elements with `word-break: break-word` keep their words whole: a word
/// breaks only where it would not fit on its own line, and a column's
/// narrowest is still its longest word (`overflow-wrap: break-word`).
/// The specification, Blitz and Chrome take it as `overflow-wrap:
/// anywhere`, so in a table short of room a column of commands or error
/// messages may shrink below its longest word while its neighbours keep
/// theirs. Readability over fidelity: commands and paths stay legible.
/// Set where the value starts (it is inherited). Returns how many changed.
pub(crate) fn break_words_as_browsers(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use style::computed_values::overflow_wrap::T as OverflowWrap;
    use style::computed_values::word_break::T as WordBreak;
    // Not where words may break anywhere anyway (a cell with a word too
    // long for any column, see [`break_long_words_in_cells`]).
    let breaks_words = |node: &blitz_dom::Node| {
        node.primary_styles().is_some_and(|s| {
            let text = s.get_inherited_text();
            text.word_break == WordBreak::BreakWord && text.overflow_wrap != OverflowWrap::Anywhere
        })
    };
    let targets: Vec<(NodeId, String)> = doc
        .tree()
        .iter()
        .filter(|(_, node)| {
            breaks_words(node)
                && !node
                    .parent
                    .and_then(|p| doc.get_node(p))
                    .is_some_and(breaks_words)
        })
        .filter_map(|(id, node)| {
            let style = node.element_data()?.attr(blitz_dom::local_name!("style"));
            let style = style.unwrap_or("").trim().trim_end_matches(';');
            Some((id, style.to_owned()))
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, style) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(
            *id,
            name,
            &format!("{style};word-break:normal !important;overflow-wrap:break-word !important"),
        );
    }
    drop(mutator);
    targets.len()
}

/// The shortest word given places to break in a table that still does not
/// fit (see [`break_identifiers_in_overflowing_tables`]).
const IDENTIFIER: usize = 12;

/// Tables still wider than their box once columns and padding gave way,
/// and cells whose words run past their edge: the `_`, `.` and `/` of
/// their cells' longer words (identifiers, paths, dotted names) and the
/// parts of camelCase names become places to break, so those wrap there
/// rather than run past the card, and cells with a word that still cannot
/// break (a commit hash) let it break anywhere. Returns how many text
/// nodes and cells changed.
pub(crate) fn break_identifiers_in_overflowing_tables(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, node)| {
            node.element_data()
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
        })
        .map(|(id, _)| id)
        .collect();
    let mut cells: Vec<NodeId> = Vec::new();
    for table in tables {
        let (own, over) = table_cells(doc, table);
        // All cells of a table wider than its box; otherwise those whose
        // words run past their own edge.
        let spills = |cell: NodeId| {
            let width = doc
                .get_node(cell)
                .map_or(0.0, |n| n.final_layout().size.width);
            cell_content_widths(doc, cell).is_some_and(|(least, _)| least > width + 1.0)
        };
        cells.extend(
            own.into_iter()
                .map(|(_, cell)| cell)
                .filter(|&cell| !holds_table(doc, cell) && (over > 1.0 || spills(cell))),
        );
    }
    let mut changed = 0;
    for cell in cells {
        changed += add_break_points(doc, cell, IDENTIFIER, true);
        // What still cannot break (a commit hash) may break anywhere.
        let Some(node) = doc.get_node(cell) else {
            continue;
        };
        let unbroken = node
            .text_content()
            .split(|c: char| c.is_whitespace() || c == '-' || c == BREAK)
            .any(|piece| piece.chars().count() >= 2 * IDENTIFIER);
        if !unbroken {
            continue;
        }
        let style = node
            .element_data()
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(cell, name, &format!("{style};overflow-wrap:anywhere"));
        changed += 1;
    }
    if changed > 0 {
        tracing::debug!(count = changed, "let words in overflowing tables break");
    }
    changed
}

/// Table cells whose content overflows them, e.g. `white-space: nowrap`
/// text in a column given `width: 250px`. Browsers widen such columns to
/// fit (a column is never narrower than its content); Blitz keeps the
/// width set on the first row as a fixed track, so the text runs under the
/// next cell. The first-row cell that sets the column gets `width: auto`,
/// which lets the column grow to its content. Returns how many changed.
pub(crate) fn widen_squeezed_columns(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let is_cell = |t: &Option<String>| matches!(t.as_deref(), Some("td" | "th"));
    // (table, left edge) of each cell whose content does not fit.
    let mut squeezed: Vec<(NodeId, f32)> = Vec::new();
    // For text running past its cell: (table, left edge, pixels missing).
    let mut short: Vec<(NodeId, f32, f32)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        if !is_cell(&tag(doc, id)) {
            continue;
        }
        // Content running past the cell: a box, or text Blitz does not
        // count as overflow (a `nowrap` date in a narrow column).
        let width = node.final_layout().size.width;
        let boxes = node.final_layout().scroll_width() > 1.0;
        let missing = if holds_table(doc, id) {
            0.0
        } else {
            cell_content_widths(doc, id).map_or(0.0, |(least, _)| least - width)
        };
        if !boxes && missing <= 1.0 {
            continue;
        }
        let x = node.absolute_position(0.0, 0.0).x;
        let mut parent = node.parent;
        while let Some(p) = parent {
            if tag(doc, p).as_deref() == Some("table") {
                if boxes {
                    squeezed.push((p, x));
                } else {
                    short.push((p, x, missing));
                }
                break;
            }
            parent = doc.get_node(p).and_then(|n| n.parent);
        }
    }
    // Text only widens its column when the table, grown by what each of
    // its columns lacks, still fits where it is; otherwise its words
    // wrap (see [`break_identifiers_in_overflowing_tables`]).
    short.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut lacking: Vec<(NodeId, f32, f32)> = Vec::new();
    for (table, x, missing) in short {
        match lacking.last_mut() {
            Some(last) if last.0 == table && (last.1 - x).abs() < 1.0 => {
                last.2 = last.2.max(missing)
            }
            _ => lacking.push((table, x, missing)),
        }
    }
    let mut tables_short: Vec<NodeId> = lacking.iter().map(|l| l.0).collect();
    tables_short.dedup();
    for table in tables_short {
        let grow: f32 = lacking.iter().filter(|l| l.0 == table).map(|l| l.2).sum();
        let Some(node) = doc.get_node(table) else {
            continue;
        };
        let room = node.parent.and_then(|p| doc.get_node(p)).map_or(0.0, |p| {
            let l = p.final_layout();
            l.size.width - l.padding.left - l.padding.right - l.border.left - l.border.right
        });
        if node.final_layout().size.width + grow <= room + 0.5 {
            squeezed.extend(lacking.iter().filter(|l| l.0 == table).map(|l| (l.0, l.1)));
        }
    }
    if squeezed.is_empty() {
        return 0;
    }
    squeezed.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    squeezed.dedup_by(|a, b| a.0 == b.0 && (a.1 - b.1).abs() < 1.0);

    // The first row of each table (inside thead/tbody, or directly).
    fn first_row(
        doc: &BaseDocument,
        id: NodeId,
        tag: &dyn Fn(&BaseDocument, NodeId) -> Option<String>,
    ) -> Option<NodeId> {
        for &child in &doc.get_node(id)?.children {
            match tag(doc, child).as_deref() {
                Some("tr") => return Some(child),
                Some("thead" | "tbody" | "tfoot") => {
                    if let Some(row) = first_row(doc, child, tag) {
                        return Some(row);
                    }
                }
                _ => {}
            }
        }
        None
    }
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    let tables: Vec<NodeId> = {
        let mut t: Vec<NodeId> = squeezed.iter().map(|s| s.0).collect();
        t.dedup();
        t
    };
    for table in tables {
        // `table-layout: fixed` keeps its column widths in browsers too.
        let fixed = doc
            .get_node(table)
            .and_then(|n| n.primary_styles())
            .is_some_and(|s| {
                s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
            });
        if fixed {
            continue;
        }
        let Some(row) = first_row(doc, table, &tag) else {
            continue;
        };
        let Some(row_node) = doc.get_node(row) else {
            continue;
        };
        let style_of = |id: NodeId| {
            doc.get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned()
        };
        // The table's `<col>`s, one a column (a pasted spreadsheet sets
        // its widths there).
        let mut cols: Vec<NodeId> = Vec::new();
        if let Some(t) = doc.get_node(table) {
            for &child in &t.children {
                match tag(doc, child).as_deref() {
                    Some("col") => cols.push(child),
                    Some("colgroup") => cols.extend(
                        doc.get_node(child)
                            .map(|g| g.children.clone())
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|&c| tag(doc, c).as_deref() == Some("col")),
                    ),
                    _ => {}
                }
            }
        }
        let mut widened = false;
        let cells = row_node
            .children
            .iter()
            .copied()
            .filter(|&c| is_cell(&tag(doc, c)));
        for (column, cell) in cells.enumerate() {
            let Some(node) = doc.get_node(cell) else {
                continue;
            };
            let left = node.absolute_position(0.0, 0.0).x;
            if squeezed
                .iter()
                .any(|&(t, x)| t == table && (x - left).abs() < 1.0)
            {
                targets.push((cell, format!("{};width:auto !important", style_of(cell))));
                if let Some(&col) = cols.get(column) {
                    targets.push((col, format!("{};width:auto !important", style_of(col))));
                }
                widened = true;
            }
        }
        // A table given a width in pixels (or points) is at least that
        // wide in a browser, and wider when its columns need it.
        let absolute = |w: &String| {
            let w = w.trim().to_ascii_lowercase();
            !w.is_empty() && !w.ends_with('%') && w != "auto"
        };
        if widened
            && asked_width(doc, table).is_some_and(|w| absolute(&w))
            && let Some(node) = doc.get_node(table)
        {
            let now = node.final_layout().size.width;
            targets.push((
                table,
                format!(
                    "{};width:auto !important;min-width:{now:.0}px !important",
                    style_of(table)
                ),
            ));
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "widened squeezed table columns");
    if std::env::var_os("MAIL_RENDER_DEBUG_WIDTH").is_some() {
        eprintln!("squeezed {squeezed:?} widened {}", targets.len());
    }
    targets.len()
}

/// Blitz draws `border-collapse: collapse` as a uniform grid using the
/// first cell's border, so tables with lines only under rows (or on the
/// rows themselves) lose them. Such tables are drawn with separate borders
/// and no spacing instead, which Blitz paints per cell; row borders move
/// onto the row's cells. Uniform grids are left alone. Returns how many
/// tables changed.
pub(crate) fn separate_collapsed_borders(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    use style::computed_values::border_collapse::T as Collapse;
    use style::values::specified::BorderStyle;
    type Au = style::values::computed::Au;

    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    // Widths (px) of the top, right, bottom and left borders, and the
    // bottom border as CSS, of an element.
    let sides = |doc: &BaseDocument, id: NodeId| -> Option<([f32; 4], String, String)> {
        let styles = doc.get_node(id)?.primary_styles()?;
        let b = styles.get_border();
        let width = |w: Au, s: BorderStyle| {
            if matches!(s, BorderStyle::None | BorderStyle::Hidden) {
                0.0
            } else {
                w.to_f32_px()
            }
        };
        let css = |w: Au, s: BorderStyle, c: &style::values::computed::Color| {
            let c = styles.resolve_color(c);
            let srgb = c.to_color_space(style::color::ColorSpace::Srgb);
            let [r, g, bl, a] = *srgb.raw_components();
            format!(
                "{}px {} rgba({},{},{},{})",
                w.to_f32_px(),
                match s {
                    BorderStyle::Dashed => "dashed",
                    BorderStyle::Dotted => "dotted",
                    BorderStyle::Double => "double",
                    _ => "solid",
                },
                (r * 255.0).round(),
                (g * 255.0).round(),
                (bl * 255.0).round(),
                a
            )
        };
        Some((
            [
                width(b.border_top_width.0, b.border_top_style),
                width(b.border_right_width.0, b.border_right_style),
                width(b.border_bottom_width.0, b.border_bottom_style),
                width(b.border_left_width.0, b.border_left_style),
            ],
            css(
                b.border_top_width.0,
                b.border_top_style,
                &b.border_top_color,
            ),
            css(
                b.border_bottom_width.0,
                b.border_bottom_style,
                &b.border_bottom_color,
            ),
        ))
    };
    let collapsed_tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(id, node)| {
            tag(doc, *id).as_deref() == Some("table")
                && node
                    .primary_styles()
                    .is_some_and(|s| s.clone_border_collapse() == Collapse::Collapse)
        })
        .map(|(id, _)| id)
        .collect();

    let mut changes: Vec<(NodeId, String)> = Vec::new();
    let mut tables = 0;
    for table in collapsed_tables {
        // This table's rows and cells (not those of tables inside it).
        let mut rows: Vec<NodeId> = Vec::new();
        let mut stack: Vec<NodeId> = doc
            .get_node(table)
            .map(|n| n.children.iter().copied().collect())
            .unwrap_or_default();
        while let Some(id) = stack.pop() {
            match tag(doc, id).as_deref() {
                Some("tr") => rows.push(id),
                Some("thead" | "tbody" | "tfoot") => {
                    if let Some(n) = doc.get_node(id) {
                        stack.extend(n.children.iter().copied());
                    }
                }
                _ => {}
            }
        }
        let cells = |row: NodeId| -> Vec<NodeId> {
            doc.get_node(row)
                .map(|n| {
                    n.children
                        .iter()
                        .copied()
                        .filter(|&c| matches!(tag(doc, c).as_deref(), Some("td" | "th")))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut first: Option<[f32; 4]> = None;
        let mut uniform = true;
        let mut row_lines: Vec<(NodeId, [f32; 4], String, String)> = Vec::new();
        for &row in &rows {
            if let Some((w, top, bottom)) = sides(doc, row)
                && w.iter().any(|&x| x > 0.0)
            {
                uniform = false;
                row_lines.push((row, w, top, bottom));
            }
            for cell in cells(row) {
                let Some((w, ..)) = sides(doc, cell) else {
                    continue;
                };
                let all_same = w.iter().all(|&x| (x - w[0]).abs() < 0.01);
                if !all_same || first.is_some_and(|f| (f[0] - w[0]).abs() > 0.01) {
                    uniform = false;
                }
                first.get_or_insert(w);
            }
        }
        if uniform {
            continue;
        }
        tables += 1;
        changes.push((
            table,
            "border-collapse:separate !important;border-spacing:0 !important".into(),
        ));
        for (row, w, top, bottom) in row_lines {
            for cell in cells(row) {
                let mut css = String::new();
                if w[0] > 0.0 {
                    css.push_str(&format!("border-top:{top} !important;"));
                }
                if w[2] > 0.0 {
                    css.push_str(&format!("border-bottom:{bottom} !important;"));
                }
                if !css.is_empty() {
                    changes.push((cell, css));
                }
            }
        }
    }
    for (id, css) in changes {
        let current = doc
            .get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(id, name, &format!("{current};{css}"));
    }
    tables
}

/// The narrowest and widest a cell's content can be laid out (border box,
/// CSS pixels): from the text layouts inside it, each with what lies
/// between it and the cell's edges (taken as much on the right as on the
/// left), and from its pictures and boxes given a width in pixels.
fn cell_content_widths(
    doc: &BaseDocument,
    cell: blitz_traits::node_id::NodeId,
) -> Option<(f32, f32)> {
    let scale = doc.viewport().scale();
    let node = doc.get_node(cell)?;
    let edge = |n: &blitz_dom::Node| {
        let l = n.final_layout();
        l.padding.left + l.padding.right + l.border.left + l.border.right
    };
    let cell_x = node.absolute_position(0.0, 0.0).x;
    let own = edge(node);
    let (mut least, mut most) = (own, own);
    let mut stack = vec![cell];
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        let Some(el) = n.element_data() else { continue };
        // Inline boxes (a badge, a picture in a line) are measured with
        // the line they sit in; their place in it is no inset.
        let inline_level = id != cell
            && n.primary_styles().is_some_and(|s| {
                s.get_box().display.outside()
                    == style::values::specified::box_::DisplayOutside::Inline
            });
        if inline_level {
            continue;
        }
        let tag: &str = el.name.local.as_ref();
        let around = 2.0 * (n.absolute_position(0.0, 0.0).x - cell_x).max(0.0);
        if let Some(inline) = el.inline_layout_data.as_ref() {
            let widths = inline
                .content_widths
                .unwrap_or_else(|| inline.layout.calculate_content_widths());
            let extra = around + edge(n);
            least = least.max(widths.min / scale + extra);
            most = most.max(widths.max / scale + extra);
        } else if tag == "img" || asked_width(doc, id).and_then(|w| fixed_px(&w)).is_some() {
            // A picture, or a box given a width in pixels.
            let w = n.final_layout().size.width + around;
            least = least.max(w);
            most = most.max(w);
        }
        stack.extend(n.children.iter().copied());
    }
    Some((least, most))
}

/// Column widths of tables too narrow for all of their content on single
/// lines, shared as a browser does (CSS automatic table layout): each
/// column gets the width of its longest word, and what is left goes to
/// the columns in proportion to how much more they could use. Blitz's
/// grid gives the narrow columns all they want first, so the others are
/// left a letter or two wide ("Trigger-ed", an address one syllable a
/// line). Only tables without tables in their cells whose content fits
/// at its narrowest; rows with spanning cells are left to follow the
/// others. Returns how many cells changed.
pub(crate) fn share_column_widths(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    use style::values::specified::box_::Display;
    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, node)| {
            node.element_data()
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
                && node.primary_styles().is_some_and(|s| {
                    s.get_box().display == Display::Table
                        && s.clone_table_layout() != style::computed_values::table_layout::T::Fixed
                })
        })
        .map(|(id, _)| id)
        .collect();
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    'tables: for table in tables {
        let (cells, _) = table_cells(doc, table);
        if cells.is_empty() {
            continue;
        }
        // Rows in order, each with its cells left to right.
        let mut rows: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        for (row, cell) in cells {
            match rows.iter_mut().find(|(r, _)| *r == row) {
                Some((_, list)) => list.push(cell),
                None => rows.push((row, vec![cell])),
            }
        }
        let x = |id: NodeId| {
            doc.get_node(id)
                .map_or(0.0, |n| n.absolute_position(0.0, 0.0).x)
        };
        for (_, list) in &mut rows {
            list.sort_by(|a, b| x(*a).total_cmp(&x(*b)));
        }
        let spans = |cell: NodeId| {
            doc.get_node(cell)
                .and_then(|n| n.element_data())
                .is_some_and(|el| {
                    [
                        blitz_dom::local_name!("colspan"),
                        blitz_dom::local_name!("rowspan"),
                    ]
                    .iter()
                    .any(|a| el.attr(a.clone()).is_some_and(|v| v.trim() != "1"))
                })
        };
        if rows
            .iter()
            .any(|(_, list)| list.iter().any(|&c| holds_table(doc, c)))
        {
            continue;
        }
        // The plain rows, one cell a column, set the widths; rows with
        // spanning cells (a note across the table) follow them.
        let columns = rows.iter().map(|(_, list)| list.len()).max().unwrap_or(0);
        if columns < 2 {
            continue;
        }
        rows.retain(|(_, list)| list.len() == columns && !list.iter().any(|&c| spans(c)));
        if rows.is_empty() {
            continue 'tables;
        }
        // The room the columns share: the first row's span, less the
        // gaps between its cells.
        let first = &rows[0].1;
        let width = |id: NodeId| {
            doc.get_node(id)
                .map_or(0.0, |n| n.final_layout().size.width)
        };
        let Some(node) = doc.get_node(table) else {
            continue;
        };
        let t = node.final_layout();
        let inner =
            t.size.width - t.padding.left - t.padding.right - t.border.left - t.border.right;
        let span = x(first[columns - 1]) + width(first[columns - 1]) - x(first[0]);
        let gaps = span - first.iter().map(|&c| width(c)).sum::<f32>();
        let room = inner - gaps.max(0.0);
        // Each column's narrowest and widest.
        let mut least = vec![0.0f32; columns];
        let mut most = vec![0.0f32; columns];
        for (_, list) in &rows {
            for (i, &cell) in list.iter().enumerate() {
                let Some((lo, hi)) = cell_content_widths(doc, cell) else {
                    continue 'tables;
                };
                // A column given a width in pixels is never narrower.
                let asked = asked_width(doc, cell)
                    .and_then(|w| fixed_px(&w))
                    .unwrap_or(0.0);
                least[i] = least[i].max(lo).max(asked);
                most[i] = most[i].max(hi).max(least[i]);
            }
        }
        let (sum_least, sum_most) = (least.iter().sum::<f32>(), most.iter().sum::<f32>());
        if sum_most <= room + 1.0 || sum_least >= room || sum_most - sum_least < 1.0 {
            continue;
        }
        let share = (room - sum_least) / (sum_most - sum_least);
        let wanted: Vec<f32> = (0..columns)
            .map(|i| least[i] + (most[i] - least[i]) * share)
            .collect();
        if first
            .iter()
            .zip(&wanted)
            .all(|(&c, w)| (width(c) - w).abs() < 2.0)
        {
            continue;
        }
        for (_, list) in &rows {
            for (&cell, w) in list.iter().zip(&wanted) {
                let style = doc
                    .get_node(cell)
                    .and_then(|n| n.element_data())
                    .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                targets.push((
                    cell,
                    format!(
                        "{style};width:{:.2}px !important;box-sizing:border-box !important",
                        w.floor()
                    ),
                ));
            }
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// Cells whose longest word is a little wider than the room for text (a
/// bold "Triggered" in a 22% column): a browser lets it run into the
/// cell's padding and the next one's, where `overflow-wrap: break-word`
/// broke it mid-word. Such words stay whole when they end before the next
/// cell's text, or within their own cell when the next one has a
/// background, which Blitz would paint over them. Returns how many
/// changed.
pub(crate) fn keep_words_whole_in_cells(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let scale = doc.viewport().scale();
    let is_cell = |node: &blitz_dom::Node| {
        node.element_data()
            .is_some_and(|el| matches!(AsRef::<str>::as_ref(&el.name.local), "td" | "th"))
    };
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        if !is_cell(node) {
            continue;
        }
        let cell = node.final_layout();
        // The word may end where the next cell's text begins, past this
        // cell's edge, as a browser lets it overflow.
        let next = node
            .parent
            .and_then(|row| doc.get_node(row))
            .and_then(|row| {
                let at = row.children.iter().position(|&c| c == id)?;
                row.children[at + 1..]
                    .iter()
                    .filter_map(|&c| doc.get_node(c))
                    .find(|n| is_cell(n))
            });
        // Blitz paints each cell's background over what came before it,
        // so only a next cell without one can be run into.
        let painted = |n: &blitz_dom::Node| {
            n.primary_styles().is_none_or(|s| {
                s.get_background()
                    .background_color
                    .resolve_to_absolute(&s.clone_color())
                    .alpha
                    > 0.0
            })
        };
        let limit = match next.filter(|n| !painted(n)) {
            Some(n) => {
                let l = n.final_layout();
                n.absolute_position(0.0, 0.0).x + l.border.left + l.padding.left - 2.0
            }
            None => node.absolute_position(0.0, 0.0).x + cell.size.width - cell.border.right,
        };
        // The text laid out in this cell (not in cells inside it).
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            let Some(n) = doc.get_node(at) else { continue };
            if at != id && is_cell(n) {
                continue;
            }
            stack.extend(n.children.iter().copied());
            let Some(el) = n.element_data() else { continue };
            let Some(inline) = el.inline_layout_data.as_ref() else {
                continue;
            };
            let l = n.final_layout();
            let left = n.absolute_position(0.0, 0.0).x + l.border.left + l.padding.left;
            let room =
                l.size.width - l.padding.left - l.padding.right - l.border.left - l.border.right;
            let word = inline
                .content_widths
                .unwrap_or_else(|| inline.layout.calculate_content_widths())
                .min
                / scale;
            if word > room + 0.5 && left + word <= limit {
                let style = el
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                targets.push((at, format!("{style};overflow-wrap:normal !important")));
            }
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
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

/// `<table align="center">` is centred in a browser (the attribute stands
/// for `margin: 0 auto`); Blitz ignores it, and the email sits at the left
/// of a wide pane (bank statements and many newsletters centre their
/// layout that way). Such tables get auto side margins, unless their own
/// style sets margins. Only attributes are read, so this is done before the
/// first layout. Returns how many changed.
pub(crate) fn center_aligned_tables(doc: &mut BaseDocument) -> usize {
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            if AsRef::<str>::as_ref(&el.name.local) != "table" {
                return None;
            }
            let align = el.attr(blitz_dom::local_name!("align"))?;
            if !align.trim().eq_ignore_ascii_case("center") {
                return None;
            }
            let style = el.attr(blitz_dom::local_name!("style")).unwrap_or("");
            let sets_margin = style.split(';').any(|decl| {
                decl.split_once(':').is_some_and(|(prop, _)| {
                    let prop = prop.trim().to_ascii_lowercase();
                    prop == "margin" || prop == "margin-left" || prop == "margin-right"
                })
            });
            (!sets_margin).then(|| {
                let style = style.trim().trim_end_matches(';');
                (id, format!("{style};margin-left:auto;margin-right:auto"))
            })
        })
        .collect();
    set_styles(doc, &targets);
    targets.len()
}

/// When a table is wider than the fixed widths its cells ask for, a
/// browser widens every column in proportion; Blitz keeps the widths and
/// leaves the rest of the table empty on the right. Emails that centre a
/// 600px column inside a full-width table cell (`<td style="width:546px">`
/// in a `width: 100%` table, its content `margin: 0 auto`) so came out at
/// the left. Such cells grow by the same factor until the row fills the
/// table (in pixels: Blitz shares percentage columns out evenly). Only
/// tables whose every row has the same cells, each with a fixed width and
/// spanning one column. Returns how many cells changed.
pub(crate) fn stretch_fixed_columns(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let shown = |doc: &BaseDocument, id: NodeId| -> bool {
        doc.get_node(id)
            .and_then(|n| n.primary_styles())
            .is_some_and(|s| s.get_box().display != style::values::specified::box_::Display::None)
    };
    let children = |doc: &BaseDocument, id: NodeId| -> Vec<NodeId> {
        doc.get_node(id)
            .map(|n| n.children.to_vec())
            .unwrap_or_default()
    };
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, n)| n.flags.is_table_root())
        .map(|(id, _)| id)
        .filter(|&id| tag(doc, id).as_deref() == Some("table"))
        .collect();
    'tables: for table in tables {
        // Its own rows: directly inside, or in its row groups.
        let mut rows: Vec<NodeId> = Vec::new();
        for child in children(doc, table) {
            match tag(doc, child).as_deref() {
                Some("tr") => rows.push(child),
                Some("thead" | "tbody" | "tfoot") => rows.extend(
                    children(doc, child)
                        .into_iter()
                        .filter(|&r| tag(doc, r).as_deref() == Some("tr")),
                ),
                _ => {}
            }
        }
        let rows: Vec<Vec<NodeId>> = rows
            .into_iter()
            .filter(|&r| shown(doc, r))
            .map(|r| {
                children(doc, r)
                    .into_iter()
                    .filter(|&c| matches!(tag(doc, c).as_deref(), Some("td" | "th")))
                    .filter(|&c| shown(doc, c))
                    .collect()
            })
            .collect();
        let Some(columns) = rows.first().map(Vec::len) else {
            continue;
        };
        if columns == 0 || rows.iter().any(|r| r.len() != columns) {
            continue;
        }
        let mut widths = vec![0.0_f32; columns];
        for row in &rows {
            for (j, &cell) in row.iter().enumerate() {
                let spans = doc
                    .get_node(cell)
                    .and_then(|n| n.element_data())
                    .and_then(|el| el.attr(blitz_dom::local_name!("colspan")))
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .unwrap_or(1);
                let Some(px) = asked_width(doc, cell).and_then(|w| absolute_px(&w)) else {
                    continue 'tables;
                };
                if spans != 1 {
                    continue 'tables;
                }
                widths[j] = widths[j].max(px);
            }
        }
        // The room the cells leave: what is right of the last cell beyond
        // the spacing left of the first.
        let Some(table_node) = doc.get_node(table) else {
            continue;
        };
        let table_width = table_node.final_layout().size.width;
        let first_row = &rows[0];
        let (Some(first), Some(last)) = (
            doc.get_node(first_row[0]),
            doc.get_node(first_row[columns - 1]),
        ) else {
            continue;
        };
        let left = first.final_layout().location.x;
        let right = last.final_layout().location.x + last.final_layout().size.width;
        let room = table_width - right - left;
        let used = right - left;
        if room <= 4.0 || used <= 0.0 || widths.iter().sum::<f32>() <= 0.0 {
            continue;
        }
        // The cells and the spacing between them grow to fill the room
        // (rounded down, so the row never ends up wider than the table).
        let factor = (used + room) / used;
        for row in &rows {
            for &cell in row {
                let Some(node) = doc.get_node(cell) else {
                    continue;
                };
                let width = (node.final_layout().size.width * factor * 100.0).floor() / 100.0;
                let style = own_style(doc, cell);
                targets.push((
                    cell,
                    format!("{style};width:{width}px !important;box-sizing:border-box"),
                ));
            }
        }
    }
    set_styles(doc, &targets);
    tracing::debug!(
        count = targets.len(),
        "stretched fixed columns to their table"
    );
    targets.len()
}
