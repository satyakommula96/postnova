// SPDX-License-Identifier: GPL-3.0-only

//! An event's notes. iCalendar calls them plain text, but Google Calendar
//! and others write HTML there once any formatting is used.

use crate::document::{self, Block, BlockKind};

/// Tags calendars write in notes. Others, like `<ada@example.com>`, are
/// what someone typed.
const TAGS: &[&str] = &[
    "a",
    "b",
    "blockquote",
    "body",
    "br",
    "div",
    "em",
    "font",
    "h1",
    "h2",
    "h3",
    "h4",
    "hr",
    "html",
    "i",
    "li",
    "ol",
    "p",
    "pre",
    "s",
    "span",
    "strong",
    "table",
    "u",
    "ul",
];
/// With these the HTML says itself where lines end.
const BLOCK_TAGS: &[&str] = &[
    "blockquote",
    "body",
    "div",
    "html",
    "li",
    "p",
    "pre",
    "table",
];

/// The notes as styled blocks, with their web addresses as links.
pub fn blocks(notes: &str) -> Vec<Block> {
    let notes = notes.trim();
    if !has_tag(notes, TAGS) {
        return document::from_plain(notes);
    }
    // Google keeps the lines as typed between its tags.
    let mut blocks = if has_tag(notes, BLOCK_TAGS) {
        document::from_html(notes)
    } else {
        document::from_html(&notes.replace("\r\n", "\n").replace('\n', "<br>"))
    };
    for block in &mut blocks {
        if let Block::Text { spans, .. } = block {
            *spans = std::mem::take(spans)
                .into_iter()
                .flat_map(document::with_links)
                .collect();
        }
    }
    blocks
}

/// The notes without tags, to edit them.
pub fn plain(notes: &str) -> String {
    if !has_tag(notes, TAGS) {
        return notes.to_owned();
    }
    let mut text = String::new();
    let mut in_list = false;
    for block in blocks(notes) {
        let item = match &block {
            Block::Text {
                kind: BlockKind::ListItem { marker, .. },
                ..
            } => Some(format!("{marker} ")),
            _ => None,
        };
        if !text.is_empty() {
            text.push_str(if in_list && item.is_some() {
                "\n"
            } else {
                "\n\n"
            });
        }
        in_list = item.is_some();
        text.push_str(&item.unwrap_or_default());
        text.push_str(&block.text());
    }
    text
}

/// Whether `text` has one of `tags`, opening or closing.
fn has_tag(text: &str, tags: &[&str]) -> bool {
    text.split('<').skip(1).any(|after| {
        let Some((tag, _)) = after.split_once('>') else {
            return false;
        };
        let tag = tag.strip_prefix('/').unwrap_or(tag);
        let end = tag
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(tag.len());
        let (name, rest) = tag.split_at(end);
        let rest = rest.trim();
        tags.iter().any(|t| t.eq_ignore_ascii_case(name))
            && (rest.is_empty() || rest == "/" || rest.contains('='))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(notes: &str) -> Vec<String> {
        blocks(notes).iter().map(Block::text).collect()
    }

    #[test]
    fn tags_are_formatting_not_text() {
        let notes = "<br><b>OFFICE CLOSED - DECEMBER 28 thru JANUARY 1. </b><br><b><br></b><br><b>ENJOY!!</b>";
        let shown = texts(notes).join("\n");
        assert!(shown.starts_with("OFFICE CLOSED"), "{shown:?}");
        assert!(shown.ends_with("\nENJOY!!"), "{shown:?}");
        assert!(!shown.contains('<'));
        let Block::Text { spans, .. } = &blocks(notes)[0] else {
            panic!()
        };
        assert!(spans.iter().any(|s| s.bold && s.text.contains("ENJOY")));
    }

    #[test]
    fn lines_between_tags_are_kept() {
        assert_eq!(
            texts("<b>Agenda</b>\nFirst\nSecond"),
            ["Agenda\nFirst\nSecond"]
        );
        assert_eq!(texts("<p>One</p>\n<p>Two</p>"), ["One", "Two"]);
    }

    #[test]
    fn addresses_are_links_with_or_without_tags() {
        for notes in [
            "Join https://meet.example.org/x now",
            "<b>Join</b> https://meet.example.org/x now",
        ] {
            let Block::Text { spans, .. } = &blocks(notes)[0] else {
                panic!()
            };
            assert!(
                spans
                    .iter()
                    .any(|s| s.link.as_deref() == Some("https://meet.example.org/x")
                        && s.text == "https://meet.example.org/x"),
                "{notes}"
            );
        }
    }

    #[test]
    fn what_someone_typed_is_left_alone() {
        for notes in [
            "Ask Ada <ada@example.org>",
            "if a <b and c> d",
            "1 < 2",
            "<https://example.org/a>",
        ] {
            assert_eq!(plain(notes), notes);
        }
        assert_eq!(
            texts("Ask Ada <ada@example.org>"),
            ["Ask Ada <ada@example.org>"]
        );
    }

    #[test]
    fn plain_text_to_edit() {
        assert_eq!(
            plain("<p>Bring:</p><ul><li>tea</li><li>cake</li></ul><p>See &amp; hear</p>"),
            "Bring:\n\n• tea\n• cake\n\nSee & hear"
        );
    }
}
