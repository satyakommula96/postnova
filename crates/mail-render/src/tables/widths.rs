// SPDX-License-Identifier: GPL-3.0-only

//! Tables' widths: fitting their content and the pane, and centring.

use super::*;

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
