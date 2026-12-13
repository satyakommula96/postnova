// SPDX-License-Identifier: GPL-3.0-only

//! Places to break long words and identifiers in tables.

use super::*;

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
