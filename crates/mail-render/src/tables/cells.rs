// SPDX-License-Identifier: GPL-3.0-only

//! Table cells: made blocks, their heights, spans and padding.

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

/// In a browser a table's or table cell's height is only its least
/// height: taller content makes it taller. Blitz keeps it, and the
/// content spills over what follows (Outlook newsletters give their text
/// cells a fixed `height: 324.8pt`; Kotak's footer links sit in a table
/// of `height: 10px`, the next row painted over their lower half). Where
/// the content is taller, such heights become least heights. Returns how
/// many elements changed.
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
        let table = node.flags.is_table_root();
        if !cell && !table {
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
        // A table's cells are placed relative to it, whatever their row.
        let content: Vec<blitz_traits::node_id::NodeId> = if table {
            table_cells(doc, id)
                .0
                .into_iter()
                .map(|(_, cell)| cell)
                .collect()
        } else {
            node.children.to_vec()
        };
        let bottom = content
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
