// SPDX-License-Identifier: GPL-3.0-only

//! Fix-ups for boxes other than tables: scroll areas, right-to-left lists and one-sided borders.

use super::*;

/// Collapsed `<details>` (a script, a log, a stack trace under its
/// summary) open: the page is a picture, so a click could not open them,
/// and what they hold would be out of reach. As a browser prints them.
/// Returns how many opened.
pub(crate) fn open_details(doc: &mut BaseDocument) -> usize {
    let closed: Vec<_> = doc
        .tree()
        .iter()
        .filter(|(_, node)| {
            node.element_data().is_some_and(|el| {
                AsRef::<str>::as_ref(&el.name.local) == "details"
                    && el.attr(blitz_dom::local_name!("open")).is_none()
            })
        })
        .map(|(id, _)| id)
        .collect();
    let mut mutator = doc.mutate();
    for &id in &closed {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("open"),
        );
        mutator.set_attribute(id, name, "");
    }
    drop(mutator);
    closed.len()
}

/// `bgcolor` read as a browser reads it. Blitz takes `#FFF` for `#0F0F0F`,
/// near black (each digit as a whole value), and knows neither colour names
/// (`white`) nor hex without `#`. Each becomes `#rrggbb`, which it reads
/// right; one a browser ignores (`transparent`, empty) is left alone.
/// Returns how many changed.
pub(crate) fn legacy_background_colours(doc: &mut BaseDocument) -> usize {
    let targets: Vec<_> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let value = node
                .element_data()?
                .attr(blitz_dom::local_name!("bgcolor"))?;
            let colour = style::servo::attr::parse_legacy_color(value).ok()?;
            let [r, g, b, _] = colour
                .into_srgb_legacy()
                .raw_components()
                .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
            let hex = format!("#{r:02x}{g:02x}{b:02x}");
            (!value.trim().eq_ignore_ascii_case(&hex)).then_some((id, hex))
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, hex) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("bgcolor"),
        );
        mutator.set_attribute(*id, name, hex);
    }
    drop(mutator);
    targets.len()
}

/// Makes `overflow: auto/scroll` elements grow to their content. Returns how
/// many were changed. `hidden` and `clip` are left alone: emails use them
/// on purpose (e.g. to hide preheader text).
pub(crate) fn expand_scroll_areas(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use style::values::computed::Overflow;
    let scrolls = |o: Overflow| matches!(o, Overflow::Scroll | Overflow::Auto);
    let targets: Vec<(blitz_traits::node_id::NodeId, bool, bool, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let element = node.element_data()?;
            let styles = node.primary_styles()?;
            let (x, y) = (
                scrolls(styles.clone_overflow_x()),
                scrolls(styles.clone_overflow_y()),
            );
            let tag = AsRef::<str>::as_ref(&element.name.local).to_owned();
            // The root and body scroll the page itself.
            if !(x || y) || tag == "html" || tag == "body" {
                return None;
            }
            Some((
                id,
                x,
                y,
                element
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .to_owned(),
            ))
        })
        .collect();
    if targets.is_empty() {
        return 0;
    }
    // Boxes around a widened scroll area that clip their content (a card
    // with `overflow: hidden` for its rounded corners) would cut off what
    // the scroll area now shows: they let it show too.
    let mut unclip: Vec<(blitz_traits::node_id::NodeId, String)> = Vec::new();
    for (id, x, _, _) in &targets {
        if !x {
            continue;
        }
        let mut parent = doc.get_node(*id).and_then(|n| n.parent);
        while let Some(p) = parent {
            let Some(node) = doc.get_node(p) else { break };
            let clips = node
                .primary_styles()
                .is_some_and(|s| matches!(s.clone_overflow_x(), Overflow::Hidden | Overflow::Clip));
            let tag = node
                .element_data()
                .map(|el| AsRef::<str>::as_ref(&el.name.local).to_owned());
            if clips
                && !matches!(tag.as_deref(), Some("html" | "body"))
                && !unclip.iter().any(|(u, _)| *u == p)
                && !targets.iter().any(|(t, ..)| *t == p)
            {
                let style = node
                    .element_data()
                    .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                unclip.push((p, format!("{style};overflow:visible !important")));
            }
            parent = node.parent;
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &unclip {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    for (id, x, y, style) in &targets {
        let mut css = style.trim().trim_end_matches(';').to_owned();
        if *x {
            css.push_str(";overflow-x:visible !important;max-width:none !important");
        }
        if *y {
            css.push_str(
                ";overflow-y:visible !important;max-height:none !important;height:auto !important",
            );
        }
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, &css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "expanded scroll areas");
    targets.len()
}

/// Blitz always draws `list-style-position: outside` markers to the left
/// of the item, so in a right-to-left list they land off the page or
/// under the text. Such items get `inside` markers, which are part of the
/// first line and follow its direction to the right-hand side, as in a
/// browser (only lines after the first wrap under the marker rather than
/// beside it). Returns how many changed.
pub(crate) fn rtl_list_markers_inside(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use style::computed_values::direction::T as Direction;
    use style::computed_values::list_style_position::T as Position;
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let styles = node.primary_styles()?;
            let rtl_outside = styles.get_box().display.is_list_item()
                && styles.clone_direction() == Direction::Rtl
                && styles.clone_list_style_position() == Position::Outside;
            rtl_outside.then(|| {
                let style = el
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                (id, format!("{style};list-style-position:inside !important"))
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

/// A table set `display: inline-block` (some newsletters do, to centre
/// it) lost its table layout in Blitz: its cells kept their text on one
/// line, however long, and the email grew sideways, past 4000 px. A
/// browser sizes it as it would an inline table, so it gets `display:
/// inline-table`. Returns the tables changed.
pub(crate) fn inline_block_tables(doc: &mut BaseDocument) -> Vec<blitz_traits::node_id::NodeId> {
    use blitz_traits::node_id::NodeId;
    use style::values::specified::box_::Display;
    let targets: Vec<(NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            if !node
                .data
                .is_element_with_tag_name(&blitz_dom::local_name!("table"))
                || node.primary_styles()?.get_box().display != Display::InlineBlock
            {
                return None;
            }
            let style = node
                .element_data()?
                .attr(blitz_dom::local_name!("style"))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            Some((id, format!("{style};display:inline-table !important")))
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
    let tables: Vec<NodeId> = targets.into_iter().map(|(id, _)| id).collect();
    // Laid out as blocks, the row groups and rows list their children for
    // layout; as a table, the table lays those out itself. Lists left over
    // would name children that now belong to the table.
    for id in table_rows(doc, &tables) {
        if let Some(node) = doc.get_node_mut(id) {
            *node.layout_children.borrow_mut() = None;
        }
    }
    tables
}

/// The row groups and rows inside `tables`.
fn table_rows(
    doc: &BaseDocument,
    tables: &[blitz_traits::node_id::NodeId],
) -> Vec<blitz_traits::node_id::NodeId> {
    use style::values::specified::box_::Display;
    let mut rows = Vec::new();
    let mut todo: Vec<_> = tables
        .iter()
        .filter_map(|&t| doc.get_node(t))
        .flat_map(|n| n.children.clone())
        .collect();
    while let Some(id) = todo.pop() {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        let shown = node.primary_styles().map(|s| s.get_box().display);
        if matches!(
            shown,
            Some(
                Display::TableRowGroup
                    | Display::TableHeaderGroup
                    | Display::TableFooterGroup
                    | Display::TableRow
            )
        ) {
            rows.push(id);
            todo.extend(node.children.iter().copied());
        }
    }
    rows
}

/// The row groups and rows of `tables` keep the size they had when the
/// tables were laid out as blocks: Blitz lays out a table's cells and
/// leaves its rows alone. Those sizes are cleared, as an ordinary table's
/// rows have none, so they do not count towards the page's width.
pub(crate) fn clear_former_row_sizes(
    doc: &mut BaseDocument,
    tables: &[blitz_traits::node_id::NodeId],
) {
    for id in table_rows(doc, tables) {
        if let Some(node) = doc.get_node_mut(id) {
            *node.final_layout_mut() = Default::default();
        }
    }
}

/// Blitz sizes an `inline-flex` or `inline-grid` box to its content on one
/// line, however wide that is; a browser stops it at the width its
/// container has, and the text inside wraps. Jira notifications set their
/// issue title link `display: inline-flex`, so a long title ran off the
/// page on one line and made the whole email scroll sideways. Such boxes
/// wider than their container get `max-width: 100%`. Returns how many
/// changed.
pub(crate) fn fit_inline_boxes(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use style::values::specified::box_::{Display, DisplayOutside};
    let display = |doc: &BaseDocument, id: NodeId| -> Option<Display> {
        Some(doc.get_node(id)?.primary_styles()?.get_box().display)
    };
    let targets: Vec<(NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let shown = display(doc, id)?;
            if shown != Display::InlineFlex && shown != Display::InlineGrid {
                return None;
            }
            // The block it sits in, past any inline elements around it.
            let mut up = node.parent;
            let container = loop {
                let p = up?;
                if display(doc, p)?.outside() != DisplayOutside::Inline {
                    break doc.get_node(p)?;
                }
                up = doc.get_node(p)?.parent;
            };
            let outer = container.final_layout();
            let room = outer.size.width
                - outer.padding.left
                - outer.padding.right
                - outer.border.left
                - outer.border.right;
            (room > 0.0 && node.final_layout().size.width > room + 1.0).then(|| {
                let style = node
                    .element_data()?
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                Some((id, format!("{style};max-width:100% !important")))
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

/// Blitz clips `text-overflow: ellipsis` text where its box ends, often
/// mid-letter, without the "…" (a long file name in a Gmail Drive chip, a
/// heading in a narrow column). Text that overflows such a box, a single
/// line of text in either direction, alone or in inline elements (a bold
/// name, a link), is cut at the last letter in reading order that leaves
/// room for "…", which follows it. Returns how many boxes changed.
pub(crate) fn ellipsize_overflowing_text(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use parley::layout::PositionedLayoutItem;
    use style::values::computed::Overflow;
    use style::values::specified::box_::DisplayOutside;
    use style::values::specified::text::TextOverflowSide;
    let scale = doc.viewport().scale();
    // The text nodes inside an element, in order, if all it holds is text
    // and inline elements around text.
    fn text_nodes(doc: &BaseDocument, id: NodeId, out: &mut Vec<NodeId>) -> bool {
        let Some(node) = doc.get_node(id) else {
            return false;
        };
        node.children.iter().all(|&c| {
            let Some(child) = doc.get_node(c) else {
                return false;
            };
            if child.text_data().is_some() {
                out.push(c);
                return true;
            }
            let Some(el) = child.element_data() else {
                return true;
            };
            let tag: &str = el.name.local.as_ref();
            let inline = child.primary_styles().is_some_and(|s| {
                let display = s.get_box().display;
                display.outside() == DisplayOutside::Inline && display.is_inline_flow()
            });
            inline && !matches!(tag, "img" | "br" | "svg") && text_nodes(doc, c, out)
        })
    }
    let collapse = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut boxes = 0;
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        let Some(styles) = node.primary_styles() else {
            continue;
        };
        let overflow = &styles.get_text().text_overflow;
        let ellipsis = matches!(overflow.second, TextOverflowSide::Ellipsis)
            || (overflow.sides_are_logical && matches!(overflow.first, TextOverflowSide::Ellipsis));
        if !ellipsis || styles.get_box().overflow_x == Overflow::Visible {
            continue;
        }
        let mut texts = Vec::new();
        if !text_nodes(doc, id, &mut texts) || texts.is_empty() {
            continue;
        }
        let Some(inline) = node
            .element_data()
            .and_then(|el| el.inline_layout_data.as_ref())
        else {
            continue;
        };
        let layout = &inline.layout;
        let Some(line) = layout.lines().next() else {
            continue;
        };
        if layout.lines().nth(1).is_some() {
            continue;
        }
        let outer = node.final_layout();
        let room = outer.size.width
            - outer.padding.left
            - outer.padding.right
            - outer.border.left
            - outer.border.right;
        if room <= 0.0 || layout.width() / scale <= room + 0.5 {
            continue;
        }
        // Room for the text before "…", about an em wide. The letters are
        // counted in reading order, whichever way they run on the line.
        let em = styles.get_font().font_size.computed_size().px();
        let limit = (room - em) * scale;
        let mut clusters: Vec<(usize, f32)> = Vec::new();
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(run) = item {
                for cluster in run.run().clusters() {
                    clusters.push((cluster.text_range().start, cluster.advance()));
                }
            }
        }
        clusters.sort_by_key(|c| c.0);
        let mut x = 0.0;
        let Some(cut) = clusters.iter().find_map(|&(start, advance)| {
            x += advance;
            (x > limit).then_some(start)
        }) else {
            continue;
        };
        // Where each text node's text lies in the line's, to cut the one
        // the cut falls in and empty those after it.
        let mut edits = Vec::new();
        let mut at = 0;
        let mut placed = false;
        let mut found_all = true;
        for &t in &texts {
            let Some(own) = doc.get_node(t).and_then(|n| n.text_data()) else {
                continue;
            };
            let own = collapse(&own.content);
            if own.is_empty() {
                if placed {
                    edits.push((t, String::new()));
                }
                continue;
            }
            let Some(start) = inline.text.get(at..).and_then(|rest| rest.find(&own)) else {
                found_all = false;
                break;
            };
            let start = at + start;
            let end = start + own.len();
            at = end;
            if placed {
                edits.push((t, String::new()));
            } else if cut <= start {
                // The cut falls between nodes: "…" takes this one's place.
                edits.push((t, "…".to_owned()));
                placed = true;
            } else if cut < end {
                let kept = inline.text.get(start..cut).unwrap_or("").trim_end();
                edits.push((t, format!("{kept}…")));
                placed = true;
            }
        }
        if !found_all || !placed {
            continue;
        }
        boxes += 1;
        targets.extend(edits);
    }
    let mut mutator = doc.mutate();
    for (id, text) in &targets {
        mutator.set_node_text(*id, text);
    }
    drop(mutator);
    boxes
}

/// Text that may not wrap (`white-space: nowrap`, a footer line, a long
/// heading) and so runs past the pane, or makes its table wider than its
/// box: a browser would scroll the page sideways, which a painted page
/// does badly, so it wraps. Clipped boxes (an ellipsis), scroll areas and
/// preformatted text are left alone. Returns how many changed.
pub(crate) fn wrap_text_running_past_its_box(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use style::computed_values::text_wrap_mode::T as TextWrapMode;
    use style::computed_values::white_space_collapse::T as WhiteSpaceCollapse;
    use style::values::computed::Overflow;
    let scale = doc.viewport().scale();
    let pane = doc.viewport().window_size.0 as f32 / scale;
    let no_wrap = |node: &blitz_dom::Node| {
        node.primary_styles().is_some_and(|s| {
            let text = s.get_inherited_text();
            text.text_wrap_mode == TextWrapMode::Nowrap
                && text.white_space_collapse == WhiteSpaceCollapse::Collapse
        })
    };
    // Tables (or their cells) reaching past the box they are in.
    let overflowing: std::collections::HashSet<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, n)| {
            n.element_data()
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
        })
        .map(|(id, _)| id)
        .filter(|&t| {
            let Some(table) = doc.get_node(t) else {
                return false;
            };
            let over = crate::tables::table_cells(doc, t).1.max(0.0);
            let right =
                table.absolute_position(0.0, 0.0).x + table.final_layout().size.width + over;
            let Some(parent) = table.parent.and_then(|p| doc.get_node(p)) else {
                return false;
            };
            let l = parent.final_layout();
            let room = parent.absolute_position(0.0, 0.0).x + l.size.width
                - l.padding.right
                - l.border.right;
            right > room + 1.0
        })
        .collect();
    let in_overflowing_table = |node: &blitz_dom::Node| {
        let mut at = node.parent;
        while let Some(p) = at {
            if overflowing.contains(&p) {
                return true;
            }
            at = doc.get_node(p).and_then(|n| n.parent);
        }
        false
    };
    // Scroll areas are widened to show what they hold, and scroll
    // sideways with the page (see `expand_scroll_areas`).
    let in_scroll_area = |node: &blitz_dom::Node| {
        let mut at = node.parent;
        while let Some(p) = at.and_then(|p| doc.get_node(p)) {
            if p.primary_styles().is_some_and(|s| {
                matches!(s.get_box().overflow_x, Overflow::Auto | Overflow::Scroll)
            }) {
                return true;
            }
            at = p.parent;
        }
        false
    };
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        let Some(el) = node.element_data() else {
            continue;
        };
        // Where nowrap starts, not each element inside it.
        if !no_wrap(node)
            || node
                .parent
                .and_then(|p| doc.get_node(p))
                .is_some_and(no_wrap)
        {
            continue;
        }
        // How far its lines reach: those of the box they are laid out in
        // (itself, or the nearest block around it), or else the box
        // around it.
        let mut at = Some(node);
        let container = loop {
            let Some(n) = at else { break None };
            if n.element_data()
                .is_some_and(|e| e.inline_layout_data.is_some())
            {
                break Some(n);
            }
            at = n.parent.and_then(|p| doc.get_node(p));
        };
        let (boxed, right) = match container {
            Some(c) => {
                let l = c.final_layout();
                let lines = c
                    .element_data()
                    .and_then(|e| e.inline_layout_data.as_ref())
                    .map_or(l.size.width, |i| i.layout.width() / scale);
                (
                    c,
                    c.absolute_position(0.0, 0.0).x + l.border.left + l.padding.left + lines,
                )
            }
            None => {
                let Some(p) = node.parent.and_then(|p| doc.get_node(p)) else {
                    continue;
                };
                (
                    p,
                    p.absolute_position(0.0, 0.0).x + p.final_layout().size.width,
                )
            }
        };
        let clipped = boxed
            .primary_styles()
            .is_some_and(|s| s.get_box().overflow_x != Overflow::Visible);
        if clipped || in_scroll_area(node) || (right <= pane + 0.5 && !in_overflowing_table(node)) {
            continue;
        }
        let style = el
            .attr(blitz_dom::local_name!("style"))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        targets.push((id, format!("{style};white-space:normal !important")));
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
