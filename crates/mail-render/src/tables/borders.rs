// SPDX-License-Identifier: GPL-3.0-only

//! Collapsed borders between cells.

use super::*;

/// One side of a border: how wide it is (0 for `none`), how strongly its
/// style wins a shared edge, and the CSS to draw it with.
#[derive(Clone, PartialEq)]
struct Side {
    width: f32,
    rank: u8,
    hidden: bool,
    css: String,
}

impl Side {
    fn none() -> Self {
        Side {
            width: 0.0,
            rank: 0,
            hidden: false,
            css: "none".into(),
        }
    }

    /// The side drawn where `self` and `other` meet, as browsers pick it
    /// (CSS 2.1, 17.6.2.1): `hidden` hides both, the wider one wins, then
    /// the stronger style; on a tie `self` wins, so pass the cell before
    /// the row or table, and the cell above or to the left first.
    fn meet(&self, other: &Side) -> Side {
        if self.hidden || other.hidden {
            return Side::none();
        }
        let wider = other.width > self.width + 0.01;
        let same = (other.width - self.width).abs() <= 0.01;
        if wider || (same && other.rank > self.rank) {
            other.clone()
        } else {
            self.clone()
        }
    }
}

/// The top, right, bottom and left sides of an element's border.
fn sides(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> Option<[Side; 4]> {
    use style::values::specified::BorderStyle;
    let styles = doc.get_node(id)?.primary_styles()?;
    let b = styles.get_border();
    let side =
        |w: style::values::computed::Au, s: BorderStyle, c: &style::values::computed::Color| {
            let (rank, name) = match s {
                BorderStyle::Hidden => {
                    return Side {
                        hidden: true,
                        ..Side::none()
                    };
                }
                BorderStyle::None => return Side::none(),
                BorderStyle::Double => (8, "double"),
                BorderStyle::Solid => (7, "solid"),
                BorderStyle::Dashed => (6, "dashed"),
                BorderStyle::Dotted => (5, "dotted"),
                BorderStyle::Ridge => (4, "ridge"),
                BorderStyle::Outset => (3, "outset"),
                BorderStyle::Groove => (2, "groove"),
                BorderStyle::Inset => (1, "inset"),
            };
            let width = w.to_f32_px();
            if width <= 0.0 {
                return Side::none();
            }
            let c = styles.resolve_color(c);
            let srgb = c.to_color_space(style::color::ColorSpace::Srgb);
            let [r, g, bl, a] = *srgb.raw_components();
            Side {
                width,
                rank,
                hidden: false,
                css: format!(
                    "{width}px {name} rgba({},{},{},{a})",
                    (r * 255.0).round(),
                    (g * 255.0).round(),
                    (bl * 255.0).round(),
                ),
            }
        };
    Some([
        side(
            b.border_top_width.0,
            b.border_top_style,
            &b.border_top_color,
        ),
        side(
            b.border_right_width.0,
            b.border_right_style,
            &b.border_right_color,
        ),
        side(
            b.border_bottom_width.0,
            b.border_bottom_style,
            &b.border_bottom_color,
        ),
        side(
            b.border_left_width.0,
            b.border_left_style,
            &b.border_left_color,
        ),
    ])
}

/// An element's background colour as CSS, unless it is transparent.
fn background(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> Option<String> {
    let styles = doc.get_node(id)?.primary_styles()?;
    let c = styles.resolve_color(&styles.get_background().background_color);
    let srgb = c.to_color_space(style::color::ColorSpace::Srgb);
    let [r, g, b, a] = *srgb.raw_components();
    (a > 0.0).then(|| {
        format!(
            "rgba({},{},{},{a})",
            (r * 255.0).round(),
            (g * 255.0).round(),
            (b * 255.0).round()
        )
    })
}

/// Blitz draws `border-collapse: collapse` as a uniform grid in the first
/// cell's top border, so tables whose cells differ lose lines (those only
/// under rows, or on the rows themselves) or draw them in the wrong colour
/// (a dark header's border on every line). Such tables are drawn with
/// separate borders and no spacing instead, which Blitz paints per cell:
/// each edge two cells share is drawn once, by the cell above or to the
/// left, with the border a browser would pick there, and the table's own
/// border moves onto its outer cells. A table that clips its content to
/// rounded corners gives its corner cells those corners, so their borders
/// follow the curve. Uniform grids are left alone. Returns how many tables
/// changed.
pub(crate) fn separate_collapsed_borders(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    use style::computed_values::border_collapse::T as Collapse;
    use style::computed_values::overflow_x::T as Overflow;
    type Au = style::values::computed::Au;

    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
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
        // Each cell with its sides (its row's lines above and below
        // included) and its border box, in page coordinates.
        let mut cells: Vec<(NodeId, [Side; 4], [f32; 4])> = Vec::new();
        let mut cell_rows: Vec<NodeId> = Vec::new();
        let mut first: Option<Side> = None;
        let mut uniform = true;
        for &row in &rows {
            let row_sides = sides(doc, row);
            if row_sides
                .as_ref()
                .is_some_and(|s| s.iter().any(|x| x.width > 0.0 || x.hidden))
            {
                uniform = false;
            }
            let Some(node) = doc.get_node(row) else {
                continue;
            };
            for &cell in &node.children {
                if !matches!(tag(doc, cell).as_deref(), Some("td" | "th")) {
                    continue;
                }
                let (Some(mut s), Some(n)) = (sides(doc, cell), doc.get_node(cell)) else {
                    continue;
                };
                let f = first.get_or_insert_with(|| s[0].clone());
                if s.iter().any(|x| x != f) {
                    uniform = false;
                }
                if let Some(r) = &row_sides {
                    s[0] = s[0].meet(&r[0]);
                    s[2] = s[2].meet(&r[2]);
                }
                let p = n.absolute_position(0.0, 0.0);
                let size = n.final_layout().size;
                cells.push((cell, s, [p.x, p.y, p.x + size.width, p.y + size.height]));
                cell_rows.push(row);
            }
        }
        if uniform || cells.is_empty() {
            continue;
        }
        tables += 1;

        let Some(own) = sides(doc, table) else {
            continue;
        };
        // How far apart neighbouring cells may be: the gutter Blitz leaves
        // for the collapsed border between them, and some slack.
        let gap = cells
            .iter()
            .flat_map(|(_, s, _)| s.iter().map(|x| x.width))
            .fold(0.0f32, f32::max)
            + 1.0;
        let min_x = cells.iter().map(|c| c.2[0]).fold(f32::MAX, f32::min);
        let min_y = cells.iter().map(|c| c.2[1]).fold(f32::MAX, f32::min);
        let max_x = cells.iter().map(|c| c.2[2]).fold(f32::MIN, f32::max);
        let max_y = cells.iter().map(|c| c.2[3]).fold(f32::MIN, f32::max);
        let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| a1.min(b1) - a0.max(b0) > 0.5;
        // Cells just below or right of cell `i`.
        let below = |i: usize| -> Vec<usize> {
            let a = cells[i].2;
            (0..cells.len())
                .filter(|&j| {
                    let b = cells[j].2;
                    j != i
                        && b[1] >= a[3] - 0.5
                        && b[1] <= a[3] + gap
                        && overlap(a[0], a[2], b[0], b[2])
                })
                .collect()
        };
        let right = |i: usize| -> Vec<usize> {
            let a = cells[i].2;
            (0..cells.len())
                .filter(|&j| {
                    let b = cells[j].2;
                    j != i
                        && b[0] >= a[2] - 0.5
                        && b[0] <= a[2] + gap
                        && overlap(a[1], a[3], b[1], b[3])
                })
                .collect()
        };

        let mut out: Vec<[Side; 4]> = cells.iter().map(|c| c.1.clone()).collect();
        let mut has_above = vec![false; cells.len()];
        let mut has_left = vec![false; cells.len()];
        for i in 0..cells.len() {
            let under = below(i);
            if !under.is_empty() {
                let mut edge = cells[i].1[2].clone();
                for &j in &under {
                    edge = edge.meet(&cells[j].1[0]);
                    has_above[j] = true;
                }
                out[i][2] = edge;
            }
            let beside = right(i);
            if !beside.is_empty() {
                let mut edge = cells[i].1[1].clone();
                for &j in &beside {
                    edge = edge.meet(&cells[j].1[3]);
                    has_left[j] = true;
                }
                out[i][1] = edge;
            }
        }
        for (i, (_, s, b)) in cells.iter().enumerate() {
            if has_above[i] {
                out[i][0] = Side::none();
            } else if b[1] <= min_y + gap {
                out[i][0] = s[0].meet(&own[0]);
            }
            if has_left[i] {
                out[i][3] = Side::none();
            } else if b[0] <= min_x + gap {
                out[i][3] = s[3].meet(&own[3]);
            }
            if b[3] >= max_y - gap && below(i).is_empty() {
                out[i][2] = s[2].meet(&own[2]);
            }
            if b[2] >= max_x - gap && right(i).is_empty() {
                out[i][1] = s[1].meet(&own[1]);
            }
        }

        // Rounded corners the table clips its content to.
        let mut corners: [(usize, String); 4] = Default::default();
        if let Some(styles) = doc.get_node(table).and_then(|n| n.primary_styles())
            && styles.get_box().overflow_x != Overflow::Visible
        {
            let b = styles.get_border();
            let n = doc.get_node(table).map(|n| n.final_layout().size);
            let (w, h) = n.map_or((0.0, 0.0), |s| (s.width, s.height));
            let px = |r: &style::values::computed::BorderCornerRadius| {
                let x = r.0.width.0.to_used_value(Au::from_f32_px(w)).to_f32_px();
                let y = r.0.height.0.to_used_value(Au::from_f32_px(h)).to_f32_px();
                (x > 0.0 || y > 0.0).then(|| format!("{x}px {y}px"))
            };
            let at = |x: f32, y: f32| {
                cells
                    .iter()
                    .position(|c| (c.2[0] - x).abs() <= gap && (c.2[1] - y).abs() <= gap)
            };
            let at_end = |x: f32, y: f32| {
                cells
                    .iter()
                    .position(|c| (c.2[2] - x).abs() <= gap && (c.2[3] - y).abs() <= gap)
            };
            let wanted = [
                ("top-left", px(&b.border_top_left_radius), at(min_x, min_y)),
                (
                    "top-right",
                    px(&b.border_top_right_radius),
                    cells.iter().position(|c| {
                        (c.2[2] - max_x).abs() <= gap && (c.2[1] - min_y).abs() <= gap
                    }),
                ),
                (
                    "bottom-right",
                    px(&b.border_bottom_right_radius),
                    at_end(max_x, max_y),
                ),
                (
                    "bottom-left",
                    px(&b.border_bottom_left_radius),
                    cells.iter().position(|c| {
                        (c.2[0] - min_x).abs() <= gap && (c.2[3] - max_y).abs() <= gap
                    }),
                ),
            ];
            for (k, (name, radius, cell)) in wanted.into_iter().enumerate() {
                if let (Some(r), Some(i)) = (radius, cell) {
                    corners[k] = (i + 1, format!("border-{name}-radius:{r} !important;"));
                }
            }
        }
        // Blitz paints a row's background behind its cells as square
        // boxes, past any clip: a row reaching a rounded corner hands its
        // background to its cells, which round it with their corners.
        let mut handed: Vec<NodeId> = Vec::new();
        for &(c, _) in &corners {
            let Some(row) = c.checked_sub(1).map(|i| cell_rows[i]) else {
                continue;
            };
            if handed.contains(&row) {
                continue;
            }
            let Some(color) = background(doc, row) else {
                continue;
            };
            handed.push(row);
            changes.push((row, "background-color:transparent !important".into()));
            for (i, &r) in cell_rows.iter().enumerate() {
                if r == row && background(doc, cells[i].0).is_none() {
                    changes.push((cells[i].0, format!("background-color:{color} !important")));
                }
            }
        }

        changes.push((
            table,
            "border-collapse:separate !important;border-spacing:0 !important;border:none !important"
                .into(),
        ));
        for (i, (cell, _, _)) in cells.iter().enumerate() {
            let [t, r, b, l] = &out[i];
            let mut css = format!(
                "border-top:{} !important;border-right:{} !important;border-bottom:{} !important;border-left:{} !important;",
                t.css, r.css, b.css, l.css
            );
            for (c, radius) in &corners {
                if *c == i + 1 {
                    css.push_str(radius);
                }
            }
            changes.push((*cell, css));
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
