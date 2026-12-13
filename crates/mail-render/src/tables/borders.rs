// SPDX-License-Identifier: GPL-3.0-only

//! Collapsed borders between cells.

use super::*;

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
