// SPDX-License-Identifier: GPL-3.0-only

//! Text selection and links under the pointer.

use std::ops::Range;

use blitz_traits::node_id::NodeId;
use unicode_segmentation::UnicodeSegmentation;

use super::*;

/// Sets the text selection (see [`Renderer::select`]) and repaints the
/// rows of `strips` where it was or now is.
pub(crate) fn select(
    doc: &mut BaseDocument,
    painting: &mut Painting,
    span: Option<((f32, f32), (f32, f32))>,
    unit: Unit,
    strips: &[usize],
) -> Selection {
    let anchor = span.and_then(|((x, y), _)| text_position_near(doc, x, y));
    match (span, anchor) {
        (Some((_, (x, y))), Some(anchor)) => {
            let focus = text_position_near(doc, x, y).unwrap_or(anchor);
            doc.set_text_selection(anchor.0, anchor.1, focus.0, focus.1);
            if unit != Unit::Character {
                grow_to_units(doc, anchor, focus, unit);
            }
        }
        _ => doc.clear_text_selection(),
    }
    let rows = selected_rows(doc, painting.scale, painting.height);
    let changed = match (painting.selected_rows, rows) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    };
    painting.selected_rows = rows;
    let mut patches = Vec::new();
    if let Some((from, to)) = changed {
        for &index in strips {
            let Some(&(top, Place { width, height, .. })) = painting.strips.get(index) else {
                continue;
            };
            let (start, end) = (from.max(top), to.min(top + height));
            if start >= end {
                continue;
            }
            doc.set_viewport_scroll(blitz_dom::Point {
                x: 0.0,
                y: f64::from(start) / f64::from(painting.scale),
            });
            let h = end - start;
            let mut pixels = anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
                |scene| blitz_paint::paint_scene(scene, doc, painting.scale as f64, width, h, 0, 0),
                width,
                h,
            );
            if painting.options.dark {
                darken(&mut pixels, width, start, h, &painting.pictures);
            }
            patches.push(Patch {
                strip: index,
                top: start - top,
                width,
                height: h,
                pixels,
            });
        }
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
    }
    Selection {
        // Without the places to break added to identifiers (see
        // `with_break_points`), which would come along when pasted.
        text: doc
            .get_selected_text()
            .map(|t| t.replace(crate::tables::BREAK, ""))
            .filter(|t| !t.trim().is_empty()),
        patches,
    }
}

/// Selects from `anchor` to `focus` (already selected) with the words or
/// paragraphs both are in.
fn grow_to_units(
    doc: &mut BaseDocument,
    anchor: (NodeId, usize),
    focus: (NodeId, usize),
    unit: Unit,
) {
    let around = |(node, offset): (NodeId, usize)| {
        let text = doc
            .get_node(node)
            .and_then(|n| n.element_data())
            .and_then(|e| e.inline_layout_data.as_ref())
            .map_or("", |layout| layout.text.as_str());
        match unit {
            Unit::Character => offset..offset,
            Unit::Word => word_at(text, offset),
            Unit::Paragraph => paragraph_at(text, offset),
        }
    };
    let (a, f) = (around(anchor), around(focus));
    // The ranges come in the order of the page.
    let backwards = if anchor.0 == focus.0 {
        focus.1 < anchor.1
    } else {
        doc.get_text_selection_ranges()
            .first()
            .is_some_and(|(first, ..)| *first == focus.0)
    };
    let (from, to) = if backwards {
        (a.end, f.start)
    } else {
        (a.start, f.end)
    };
    doc.set_text_selection(anchor.0, from, focus.0, to);
}

/// The word at byte `offset`, or just before it: the caret is put after a
/// letter clicked on its right half. A code, an address or a file name
/// (`ZX-4471`, `me@example.com`) is one word, as it is copied whole.
pub(crate) fn word_at(text: &str, offset: usize) -> Range<usize> {
    let parts: Vec<(usize, &str)> = text.split_word_bound_indices().collect();
    let is_word = |i: usize| parts[i].1.contains(char::is_alphanumeric);
    let is_break = |i: usize| parts[i].1.chars().all(|c| c == crate::tables::BREAK);
    let joins = |i: usize| matches!(parts[i].1, "-" | "." | "_" | "@" | "+" | "/");
    let Some(mut at) = parts.iter().rposition(|(start, _)| *start <= offset) else {
        return 0..0;
    };
    if !is_word(at) && parts[at].0 == offset && at > 0 && is_word(at - 1) {
        at -= 1;
    }
    // The next word in a direction, over one joining sign and the places
    // to break added beside it.
    let next = |from: usize, step: isize| -> Option<usize> {
        let (mut i, mut signs, mut gap) = (from, 0, false);
        loop {
            i = i.checked_add_signed(step).filter(|i| *i < parts.len())?;
            if is_word(i) {
                return gap.then_some(i);
            }
            signs += usize::from(joins(i));
            if signs > 1 || !(joins(i) || is_break(i)) {
                return None;
            }
            gap = true;
        }
    };
    // On the sign inside a word.
    if !is_word(at)
        && let Some(left) = (0..at).rev().find(|i| is_word(*i))
        && next(left, 1).is_some_and(|right| right > at)
    {
        at = left;
    }
    let (mut first, mut last) = (at, at);
    if is_word(at) {
        while let Some(i) = next(first, -1) {
            first = i;
        }
        while let Some(i) = next(last, 1) {
            last = i;
        }
    }
    parts[first].0..parts[last].0 + parts[last].1.len()
}

/// The paragraph at byte `offset`: up to the line breaks around it.
pub(crate) fn paragraph_at(text: &str, offset: usize) -> Range<usize> {
    let offset = text.floor_char_boundary(offset);
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    start..end
}

/// The text position at CSS (x, y), or, past the end of a line, the
/// nearest one to its left (as a drag past the text selects to the end).
pub(crate) fn text_position_near(
    doc: &BaseDocument,
    x: f32,
    y: f32,
) -> Option<(blitz_traits::node_id::NodeId, usize)> {
    const STEP: f32 = 8.0;
    let mut x = x;
    loop {
        if let Some(found) = doc.find_text_position(x, y) {
            return Some(found);
        }
        if x <= 0.0 {
            return None;
        }
        x = (x - STEP).max(0.0);
    }
}

/// Physical rows covered by the boxes of selected text.
pub(crate) fn selected_rows(doc: &BaseDocument, scale: f32, height: u32) -> Option<(u32, u32)> {
    let mut rows: Option<(f32, f32)> = None;
    for (id, _, _) in doc.get_text_selection_ranges() {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        let top = node.absolute_position(0.0, 0.0).y;
        let bottom = top + node.final_layout().size.height;
        if !(top.is_finite() && bottom.is_finite()) {
            continue;
        }
        rows = Some(rows.map_or((top, bottom), |(a, b)| (a.min(top), b.max(bottom))));
    }
    let (top, bottom) = rows?;
    // A pixel of room for anti-aliased edges.
    let top = (((top * scale).floor() - 1.0).max(0.0) as u32).min(height);
    let bottom = (((bottom * scale).ceil() + 1.0).max(0.0) as u32).min(height);
    (bottom > top).then_some((top, bottom))
}

/// The link of the app's own "•••" in a page, where quoted text starts. The
/// only one found besides links to sites and addresses: a message using
/// it too could do no more than show or hide its own quoted text.
pub const QUOTE_SWITCH: &str = "postnova:quoted";

/// The `href` of the link at CSS position (x, y), if any.
pub(crate) fn link_at(doc: &BaseDocument, x: f32, y: f32) -> Option<String> {
    let hit = doc.hit(x, y)?;
    let mut node = doc.get_node(hit.node_id);
    while let Some(n) = node {
        if let Some(el) = n.element_data()
            && AsRef::<str>::as_ref(&el.name.local) == "a"
            && let Some(href) = el.attr(blitz_dom::local_name!("href"))
        {
            let href = href.trim();
            let lower = href.to_ascii_lowercase();
            if lower.starts_with("https://")
                || lower.starts_with("http://")
                || lower.starts_with("mailto:")
                || href == QUOTE_SWITCH
            {
                return Some(href.to_owned());
            }
            return None;
        }
        node = n.parent.and_then(|p| doc.get_node(p));
    }
    None
}
