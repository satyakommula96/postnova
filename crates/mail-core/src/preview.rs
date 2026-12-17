// SPDX-License-Identifier: GPL-3.0-only

//! The line of a message's text shown in lists and notifications.
//!
//! Newsletters' plain text is full of what their HTML shows otherwise: a
//! logo's name with its link, "[image: …]", rules of dashes, invisible
//! filler. Left in, that is all a preview would show.

const PREVIEW_CHARS: usize = 160;

/// A one-line summary of a message's text, skipping quoted replies, links
/// and what stands for pictures.
pub fn preview(text: &str) -> String {
    // A forward has nothing else than what it quotes.
    let own = crate::parse::own_lines(text);
    let unwrapped = if own.is_empty() {
        unwrap(text.lines())
    } else {
        unwrap(own.into_iter())
    };
    let lines = || unwrapped.iter().map(|l| clean(l));
    // Logos and "View in browser" before the message itself are passed
    // over, unless there is nothing else.
    let mut started = false;
    let message = one_line(lines().filter_map(|(line, linked)| {
        started |= !line.is_empty() && !(linked && is_caption(&line));
        started.then_some(line)
    }));
    if message.is_empty() {
        one_line(lines().map(|(line, _)| line))
    } else {
        message
    }
}

/// The lines that are not quoted, with those wrapped for sending (they end
/// in a space) put together again.
fn unwrap<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut open = false;
    for line in lines.filter(|l| !l.trim_start().starts_with('>')) {
        match out.last_mut() {
            Some(last) if open && !line.trim().is_empty() => last.push_str(line),
            _ => out.push(line.to_owned()),
        }
        open = line.ends_with(' ') && !line.trim().is_empty() && line != "-- ";
    }
    out
}

fn one_line(lines: impl Iterator<Item = String>) -> String {
    let mut out = String::new();
    let mut count = 0;
    for line in lines {
        for word in line.split_whitespace() {
            if count >= PREVIEW_CHARS {
                return out.chars().take(PREVIEW_CHARS).collect();
            }
            if !out.is_empty() {
                out.push(' ');
                count += 1;
            }
            out.push_str(word);
            count += word.chars().count();
        }
    }
    out.chars().take(PREVIEW_CHARS).collect()
}

/// Whether a line with a link is only the link's name ("Shop Logo", "View
/// in browser") rather than a sentence.
fn is_caption(line: &str) -> bool {
    line.split_whitespace().count() <= 5 && !line.ends_with(['.', ',', ':', ';', '!', '?', '…'])
}

/// A line without links, pictures, rules and filler, and whether it had a
/// link set apart in brackets.
fn clean(line: &str) -> (String, bool) {
    let line = without_pictures(line);
    let (mut line, linked) = without_links(&line);
    // What held only links.
    for pair in ["()", "( )", "[]", "[ ]", "<>", "< >"] {
        line = line.replace(pair, " ");
    }
    let words: Vec<String> = line
        .split_whitespace()
        .filter(|w| !is_rule(w))
        // Joiners matter inside words of some scripts and in emoji; alone
        // they are filler.
        .filter(|w| !w.chars().all(is_invisible))
        .map(|w| w.chars().filter(|c| !is_filler(*c)).collect())
        .collect();
    (words.join(" "), linked)
}

/// Takes out "[image: A logo]" and "[cid:logo.png]".
fn without_pictures(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let (before, tag) = rest.split_at(open);
        out.push_str(before);
        let inside = tag[1..].trim_start();
        let picture = ["image:", "cid:"].iter().any(|kind| {
            inside
                .get(..kind.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(kind))
        });
        match tag.find(']') {
            Some(close) if picture => rest = &tag[close + 1..],
            _ => {
                out.push('[');
                rest = &tag[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Takes out links in brackets after the words they belong to, and leaves
/// only the site's name of the others.
fn without_links(line: &str) -> (String, bool) {
    let mut out = String::new();
    let mut linked = false;
    let mut rest = line;
    while let Some(start) = link_start(rest) {
        let (before, link) = rest.split_at(start);
        out.push_str(before);
        let closing = match out.trim_end().chars().last() {
            Some('<') => Some('>'),
            Some('(') => Some(')'),
            Some('[') => Some(']'),
            _ => None,
        };
        let end = link
            .find(|c: char| c.is_whitespace() || "<>\"".contains(c) || Some(c) == closing)
            .unwrap_or(link.len());
        rest = &link[end..];
        if let Some(closing) = closing {
            linked = true;
            out.truncate(out.trim_end().len() - 1);
            let after = rest.trim_start();
            rest = after.strip_prefix(closing).unwrap_or(after);
            // Markdown's [words](link).
            if closing == ')'
                && out.ends_with(']')
                && let Some(open) = out.rfind('[')
            {
                out.pop();
                out.remove(open);
            }
            // As if it had never been there.
            if rest.starts_with(['.', ',', ':', ';', '!', '?', ')']) {
                out.truncate(out.trim_end().len());
            } else {
                out.push(' ');
            }
        } else {
            let address = link[..end].trim_end_matches(['.', ',', ':', ';', '!', '?', ')', ']']);
            out.push_str(site(address));
            out.push_str(&link[address.len()..end]);
        }
    }
    out.push_str(rest);
    (out, linked)
}

fn link_start(text: &str) -> Option<usize> {
    ["https://", "http://", "HTTPS://", "HTTP://"]
        .iter()
        .filter_map(|scheme| text.find(scheme))
        .min()
}

/// "example.com" of "https://www.example.com/a?b".
fn site(link: &str) -> &str {
    let address = link.split_once("://").map_or(link, |(_, rest)| rest);
    let host = address.split(['/', '?', '#']).next().unwrap_or(address);
    host.strip_prefix("www.").unwrap_or(host)
}

/// A line drawn with characters: "-----", "=====".
fn is_rule(word: &str) -> bool {
    word.chars().count() >= 3 && word.chars().all(|c| "-=_*~#+•·–—─━".contains(c))
}

/// Shows nothing and does nothing to the letters beside it.
fn is_filler(c: char) -> bool {
    matches!(
        c,
        '\u{ad}' | '\u{34f}' | '\u{200b}' | '\u{2060}'..='\u{2064}' | '\u{feff}'
    )
}

fn is_invisible(c: char) -> bool {
    is_filler(c) || matches!(c, '\u{200c}'..='\u{200f}')
}

#[cfg(test)]
mod tests {
    use super::preview;

    #[test]
    fn logos_and_their_links_are_left_out() {
        assert_eq!(
            preview(
                "Shop Logo<https://c.example/AOA7T2Xk>\nView in browser <https://c.example/v>\n\n\
                 News this month<https://c.example/n>: everything is new."
            ),
            "News this month: everything is new."
        );
        assert_eq!(
            preview("[image: Shop]\n[cid:logo.png]\nHello Ada, your order is on its way."),
            "Hello Ada, your order is on its way."
        );
        // Wrapped for sending.
        assert_eq!(
            preview("Big Shop  \r\nLogo<https://c.example/A>\r\n\r\nNews for  \r\nyou."),
            "News for you."
        );
        // With nothing else, the links' names are the message.
        assert_eq!(
            preview("Reset your password <https://c.example/r>"),
            "Reset your password"
        );
        assert_eq!(preview("https://www.example.com/a/b?c=d"), "example.com");
        assert_eq!(preview("<https://example.com/a>"), "");
    }

    #[test]
    fn links_in_a_sentence_keep_it_readable() {
        assert_eq!(
            preview("Join at https://meet.example.com/abc-defg at 5, or see https://x.org/y."),
            "Join at meet.example.com at 5, or see x.org."
        );
        assert_eq!(
            preview("Ada merged [the fix](https://x.org/1) (https://x.org/2) into [main]."),
            "Ada merged the fix into [main]."
        );
        assert_eq!(preview("Done (<https://x.org/1>) now"), "Done now");
        assert_eq!(preview("broken <https://x.org/very"), "broken");
    }

    #[test]
    fn rules_and_filler_are_left_out() {
        assert_eq!(
            preview("-----\nHello\n=======\n\u{34f} \u{200c} \u{ad}\u{200b}there\n* one - two"),
            "Hello there * one - two"
        );
        // A joiner inside a word belongs to it.
        assert_eq!(
            preview("می\u{200c}خواهم 👩\u{200d}💻"),
            "می\u{200c}خواهم 👩\u{200d}💻"
        );
    }

    #[test]
    fn quotes_are_skipped_and_long_texts_cut() {
        assert_eq!(preview("> old\nYes, fine.\n> older"), "Yes, fine.");
        assert_eq!(
            preview("Count me in.\n\nOn Wed, Bob <bob@x.org> wrote:\n> At noon."),
            "Count me in."
        );
        assert_eq!(
            preview("---------- Forwarded message ---------\nFrom: Ada"),
            "Forwarded message From: Ada"
        );
        assert_eq!(preview(&"word ".repeat(100)).chars().count(), 160);
    }
}
