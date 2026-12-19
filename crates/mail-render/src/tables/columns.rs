// SPDX-License-Identifier: GPL-3.0-only

//! Column widths: shared out as a browser does.

use super::*;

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

/// The narrowest and widest a cell's content can be laid out (border box,
/// CSS pixels): from the text layouts inside it, each with what lies
/// between it and the cell's edges (taken as much on the right as on the
/// left), and from its pictures and boxes given a width in pixels.
pub(super) fn cell_content_widths(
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
/// line). Only tables whose cells hold no fixed-width tables and whose
/// content fits at its narrowest; rows with spanning cells are left to follow the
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
        // Tables inside cells are measured with the rest of the content,
        // unless they ask for a width in pixels: those are left to the
        // fix-ups for fixed-width tables.
        if rows
            .iter()
            .any(|(_, list)| list.iter().any(|&c| holds_fixed_table(doc, c)))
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
        // Cells holding tables are measured less exactly: such tables are
        // changed only where a column is narrower than its content.
        let squeezed = first
            .iter()
            .zip(&least)
            .any(|(&c, lo)| width(c) + 1.0 < *lo);
        if !squeezed
            && rows
                .iter()
                .any(|(_, list)| list.iter().any(|&c| holds_table(doc, c)))
        {
            continue;
        }
        let wanted: Vec<f32> = if sum_most <= room + 1.0 {
            // Everything fits on one line. Blitz may still leave a column
            // narrower than its content (`<td width="0">` holding a
            // button); only then each column gets its widest, and the
            // room left over goes to them in proportion to it.
            if !squeezed || sum_most < 1.0 {
                continue;
            }
            // Columns that set a width (an avatar's 48px, a button's 0)
            // keep their widest; the others share what is left.
            let set: Vec<bool> = first
                .iter()
                .map(|&c| {
                    // Any length (Outlook writes points), a percentage,
                    // or 0.
                    asked_width(doc, c).is_some_and(|w| {
                        let w = w.trim().to_ascii_lowercase();
                        absolute_px(&w).is_some()
                            || w.ends_with('%')
                            || w.strip_suffix("px").unwrap_or(&w).trim().parse::<f32>() == Ok(0.0)
                    })
                })
                .collect();
            let free: f32 = (0..columns).filter(|&i| !set[i]).map(|i| most[i]).sum();
            if free >= 1.0 {
                let grow = (room - (sum_most - free)) / free;
                (0..columns)
                    .map(|i| if set[i] { most[i] } else { most[i] * grow })
                    .collect()
            } else {
                // Every column sets a width: as in a browser, the room
                // left over goes to them all, in proportion.
                let grow = room / sum_most;
                most.iter().map(|m| m * grow).collect()
            }
        } else {
            if sum_least >= room || sum_most - sum_least < 1.0 {
                continue;
            }
            let share = (room - sum_least) / (sum_most - sum_least);
            (0..columns)
                .map(|i| least[i] + (most[i] - least[i]) * share)
                .collect()
        };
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

/// Columns given a percentage of their table's width get it, as in a
/// browser; Blitz shares percentage columns out evenly with the rest. A
/// row of two `width: 49%` cards with an empty cell between them as a
/// gap came out as three equal columns, or as one wide card touching a
/// narrow one. The columns without a percentage share what is left in
/// proportion to their content. Only tables whose rows have the same
/// cells, none spanning, whose percentages add up to at most 100, and
/// where every column still gets its longest word. Returns how many
/// cells changed.
pub(crate) fn percent_columns(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    use style::values::specified::box_::Display;
    // The percentage a cell asks for, also once a width in pixels was
    // added after it (by an earlier go).
    let percent = |doc: &BaseDocument, cell: NodeId| -> Option<f32> {
        let el = doc.get_node(cell)?.element_data()?;
        let of = |w: &str| {
            let w = w.trim().trim_end_matches("!important").trim();
            let n = w.strip_suffix('%')?.trim().parse::<f32>().ok()?;
            (n > 0.0).then_some(n)
        };
        el.attr(blitz_dom::local_name!("style"))
            .unwrap_or("")
            .split(';')
            .filter_map(|decl| {
                let (prop, value) = decl.split_once(':')?;
                prop.trim().eq_ignore_ascii_case("width").then_some(value)
            })
            .filter_map(of)
            .next_back()
            .or_else(|| el.attr(blitz_dom::local_name!("width")).and_then(of))
    };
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
        let mut rows: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        for (row, cell) in cells {
            match rows.iter_mut().find(|(r, _)| *r == row) {
                Some((_, list)) => list.push(cell),
                None => rows.push((row, vec![cell])),
            }
        }
        // Rows holding a lone cell (a spacer row between two of cards)
        // do not count, as long as they span or are empty.
        let columns = rows.iter().map(|(_, list)| list.len()).max().unwrap_or(0);
        if columns < 2 {
            continue;
        }
        rows.retain(|(_, list)| list.len() == columns);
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
                    el.attr(blitz_dom::local_name!("colspan"))
                        .is_some_and(|v| v.trim() != "1")
                })
        };
        if rows.iter().any(|(_, list)| list.iter().any(|&c| spans(c))) {
            continue;
        }
        // Each column's percentage: the largest any of its cells asks for.
        let mut asked: Vec<Option<f32>> = vec![None; columns];
        for (_, list) in &rows {
            for (i, &cell) in list.iter().enumerate() {
                if let Some(p) = percent(doc, cell) {
                    asked[i] = Some(asked[i].map_or(p, |q: f32| q.max(p)));
                }
            }
        }
        let total: f32 = asked.iter().flatten().sum();
        if total < 1.0 || total > 100.5 {
            continue;
        }
        // The room the columns share, as in [`share_column_widths`].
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
        let first = &rows[0].1;
        let span = x(first[columns - 1]) + width(first[columns - 1]) - x(first[0]);
        let gaps = span - first.iter().map(|&c| width(c)).sum::<f32>();
        let room = inner - gaps.max(0.0);
        if room < 1.0 {
            continue;
        }
        let mut least = vec![0.0f32; columns];
        let mut most = vec![0.0f32; columns];
        for (_, list) in &rows {
            for (i, &cell) in list.iter().enumerate() {
                let Some((lo, hi)) = cell_content_widths(doc, cell) else {
                    continue 'tables;
                };
                least[i] = least[i].max(lo);
                most[i] = most[i].max(hi);
            }
        }
        // A percentage column showing nothing but pictures not loaded
        // (remote ones blocked) would be a hole beside the text: such
        // tables keep Blitz's widths, where it takes no room, until the
        // pictures come.
        let pictures_only = |i: usize| {
            most[i] < 1.0
                && rows
                    .iter()
                    .any(|(_, list)| holds_picture_not_loaded(doc, list[i]))
        };
        if (0..columns).any(|i| asked[i].is_some() && pictures_only(i)) {
            continue;
        }
        let mut wanted: Vec<f32> = asked
            .iter()
            .zip(&least)
            .map(|(p, lo)| p.map_or(0.0, |p| (room * p / 100.0).max(*lo)))
            .collect();
        let left = room - wanted.iter().sum::<f32>();
        let free: Vec<usize> = (0..columns).filter(|&i| asked[i].is_none()).collect();
        let free_least: f32 = free.iter().map(|&i| least[i]).sum();
        if left + 0.5 < free_least {
            continue;
        }
        let free_most: f32 = free.iter().map(|&i| most[i]).sum();
        for &i in &free {
            wanted[i] = if free_most >= 1.0 {
                left * most[i] / free_most
            } else {
                left / free.len() as f32
            }
            .max(least[i]);
        }
        if first
            .iter()
            .zip(&wanted)
            .all(|(&c, w)| (width(c) - w).abs() < 2.0)
        {
            continue;
        }
        // Only the percentage columns are set, in pixels: the others take
        // what is left, so the table can still grow with its box.
        for (_, list) in &rows {
            for (i, (&cell, w)) in list.iter().zip(&wanted).enumerate() {
                if asked[i].is_none() {
                    continue;
                }
                let style = own_style(doc, cell);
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
    set_styles(doc, &targets);
    targets.len()
}

/// Whether an element holds an image not loaded (yet).
fn holds_picture_not_loaded(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> bool {
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        if node.element_data().is_some_and(|el| {
            AsRef::<str>::as_ref(&el.name.local) == "img"
                && el
                    .image_data()
                    .is_none_or(|d| matches!(d, blitz_dom::node::ImageData::None))
        }) {
            return true;
        }
        stack.extend(node.children.iter().copied());
    }
    false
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
