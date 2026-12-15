// SPDX-License-Identifier: GPL-3.0-only

//! Changes to the email's HTML before it is parsed.

use super::*;

/// Wraps emoji in the text of `html` (not in tags, styles or scripts) in a
/// span that asks for [`EMOJI_FONTS`].
pub(crate) fn color_emoji(html: &str) -> String {
    // Characters shown as emoji even without U+FE0F after them.
    fn emoji_by_default(c: char) -> bool {
        let c = c as u32;
        (0x1F000..=0x1FAFF).contains(&c)
            || matches!(
                c,
                0x231A | 0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD | 0x25FE
                    | 0x2614 | 0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1
                    | 0x26AA | 0x26AB | 0x26BD | 0x26BE | 0x26C4 | 0x26C5 | 0x26CE
                    | 0x26D4 | 0x26EA | 0x26F2 | 0x26F3 | 0x26F5 | 0x26FA | 0x26FD
                    | 0x2705 | 0x270A | 0x270B | 0x2728 | 0x274C | 0x274E
                    | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF
                    | 0x2B1B | 0x2B1C | 0x2B50 | 0x2B55
            )
    }
    // Symbols that are emoji when U+FE0F follows them (ℹ️, ⚙️, ❤️, ...).
    fn symbol(c: char) -> bool {
        let c = c as u32;
        matches!(c, 0x00A9 | 0x00AE | 0x203C | 0x2049 | 0x2122 | 0x2139 | 0x2194..=0x21AA
            | 0x2300..=0x23FF | 0x24C2 | 0x25AA..=0x25FE | 0x2600..=0x27BF
            | 0x2934 | 0x2935 | 0x2B00..=0x2BFF | 0x3030 | 0x303D | 0x3297 | 0x3299)
            || (u32::from('0')..=u32::from('9')).contains(&c)
            || c == u32::from('#')
            || c == u32::from('*')
    }
    // Parts that continue an emoji: variation selector, joiner, skin
    // tones, keycap, tags.
    fn continues(c: char) -> bool {
        matches!(c as u32, 0xFE0F | 0x200D | 0x1F3FB..=0x1F3FF | 0x20E3 | 0xE0020..=0xE007F)
    }

    let mut out = String::with_capacity(html.len() + 64);
    let chars: Vec<char> = html.chars().collect();
    let lower = html.to_ascii_lowercase();
    let lower: Vec<char> = lower.chars().collect();
    let starts_with = |i: usize, s: &str| {
        s.chars()
            .enumerate()
            .all(|(k, c)| lower.get(i + k) == Some(&c))
    };
    let mut i = 0;
    let mut raw_until: Option<&str> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(end) = raw_until {
            if starts_with(i, end) {
                raw_until = None;
            }
            out.push(c);
            i += 1;
            continue;
        }
        if c == '<' {
            if starts_with(i, "<style") {
                raw_until = Some("</style");
            } else if starts_with(i, "<script") {
                raw_until = Some("</script");
            }
            // Copy the tag, quoted attribute values and all.
            let mut quote: Option<char> = None;
            while i < chars.len() {
                let t = chars[i];
                out.push(t);
                i += 1;
                match quote {
                    Some(q) if t == q => quote = None,
                    Some(_) => {}
                    None if t == '"' || t == '\'' => quote = Some(t),
                    None if t == '>' => break,
                    None => {}
                }
            }
            continue;
        }
        let next = chars.get(i + 1).copied();
        let starts = emoji_by_default(c) || (symbol(c) && next == Some('\u{FE0F}'));
        let keycap = symbol(c)
            && c.is_ascii()
            && next == Some('\u{FE0F}')
            && chars.get(i + 2) == Some(&'\u{20E3}');
        if !(starts || keycap) || (c.is_ascii() && !keycap) {
            out.push(c);
            i += 1;
            continue;
        }
        let begin = i;
        i += 1;
        while i < chars.len() {
            let t = chars[i];
            if continues(t) {
                i += 1;
                // After a joiner comes the next part of the sequence.
                if t == '\u{200D}' && i < chars.len() {
                    i += 1;
                }
            } else if (0x1F1E6..=0x1F1FF).contains(&(t as u32))
                && (0x1F1E6..=0x1F1FF).contains(&(chars[i - 1] as u32))
                && i - begin == 1
            {
                // The second letter of a flag.
                i += 1;
            } else {
                break;
            }
        }
        out.push_str("<span style=\"font-family:");
        out.push_str(EMOJI_FONTS);
        out.push_str("\">");
        out.extend(&chars[begin..i]);
        out.push_str("</span>");
    }
    out
}

/// `html` without what would fetch remote style sheets and fonts: its
/// `<link>` elements, and the `@import` rules and `@font-face` rules with
/// remote sources in its `<style>` elements. Remote content means remote
/// images only: style sheets and fonts tell the sender the email was
/// opened as surely as a tracking pixel, and Blitz holds back layout
/// until they arrive. Fonts inlined as `data:` stay.
pub(crate) fn without_remote_styles(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while at < html.len() {
        let link = lower[at..].find("<link").map(|i| at + i);
        let style = lower[at..].find("<style").map(|i| at + i);
        match (link, style) {
            (Some(l), s) if s.is_none_or(|s| l < s) => {
                // `<link ...>`, not `<linkfoo>`.
                let after = lower.as_bytes().get(l + 5).copied();
                let is_link =
                    after.is_none_or(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/');
                out.push_str(&html[at..l]);
                match lower[l..].find('>') {
                    Some(end) if is_link => at = l + end + 1,
                    _ => {
                        out.push_str(&html[l..l + 5]);
                        at = l + 5;
                    }
                }
            }
            (_, Some(s)) => {
                let Some(open_end) = lower[s..].find('>').map(|i| s + i + 1) else {
                    break;
                };
                let close = lower[open_end..]
                    .find("</style")
                    .map_or(html.len(), |i| open_end + i);
                out.push_str(&html[at..open_end]);
                out.push_str(&local_css(&html[open_end..close]));
                at = close;
            }
            _ => break,
        }
    }
    out.push_str(&html[at.min(html.len())..]);
    out
}

/// Where the at-rule starting at `start` ends: past its `;`, not counting
/// one in quotes or parentheses (a Google Fonts URL has several).
fn rule_end(css: &str, start: usize) -> usize {
    let mut quote = None;
    let mut depth = 0usize;
    for (i, c) in css[start..].char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            (None, ';') if depth == 0 => return start + i + 1,
            (None, '{' | '}') if depth == 0 => return start + i,
            _ => {}
        }
    }
    css.len()
}

/// `css` without `@import` rules and without `@font-face` rules that load
/// from the network.
fn local_css(css: &str) -> String {
    let lower = css.to_ascii_lowercase();
    let mut out = String::with_capacity(css.len());
    let mut at = 0;
    loop {
        let import = lower[at..].find("@import").map(|i| at + i);
        let face = lower[at..].find("@font-face").map(|i| at + i);
        let Some(start) = [import, face].into_iter().flatten().min() else {
            break;
        };
        out.push_str(&css[at..start]);
        if Some(start) == import {
            at = rule_end(css, start);
        } else {
            let end = lower[start..]
                .find('}')
                .map_or(css.len(), |i| start + i + 1);
            let rule = &lower[start..end];
            if rule.contains("http:")
                || rule.contains("https:")
                || rule.contains("url(//")
                || rule.contains("url('//")
                || rule.contains("url(\"//")
            {
                at = end;
            } else {
                out.push_str(&css[start..end]);
                at = end;
            }
        }
    }
    out.push_str(&css[at..]);
    out
}

/// Lengths no email means, bigger than this, are made this: a table
/// `1e64%` wide overflows Blitz's layout to infinity.
const MOST_LENGTH: f64 = 100_000.0;

/// `html` with absurd lengths (`width:1e64%`) cut down to
/// [`MOST_LENGTH`], in `<style>` elements and in `style`, `width` and
/// `height` attributes. Text and links are left as they are.
pub(crate) fn sane_lengths(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find('<') {
        let start = at + found;
        let Some(end) = lower[start..].find('>').map(|i| start + i + 1) else {
            break;
        };
        out.push_str(&html[at..start]);
        out.push_str(&sane_attributes(&html[start..end]));
        at = end;
        if lower[start..].starts_with("<style") {
            let close = lower[at..].find("</style").map_or(html.len(), |i| at + i);
            out.push_str(&sane_css(&html[at..close], true));
            at = close;
        }
    }
    out.push_str(&html[at..]);
    out
}

/// A tag with the values of its `style`, `width` and `height` attributes
/// made sane.
fn sane_attributes(tag: &str) -> String {
    let lower = tag.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(tag.len());
    let mut at = 0;
    let mut i = 0;
    while i < bytes.len() {
        let name = ["style", "width", "height"]
            .into_iter()
            .find(|n| bytes[i..].starts_with(n.as_bytes()));
        let after_space = i > 0 && bytes[i - 1].is_ascii_whitespace();
        let Some(name) = name.filter(|_| after_space) else {
            i += 1;
            continue;
        };
        let mut j = i + name.len();
        while bytes.get(j).is_some_and(u8::is_ascii_whitespace) {
            j += 1;
        }
        if bytes.get(j) != Some(&b'=') {
            i = j;
            continue;
        }
        j += 1;
        while bytes.get(j).is_some_and(u8::is_ascii_whitespace) {
            j += 1;
        }
        let (start, end) = match bytes.get(j) {
            Some(&q @ (b'"' | b'\'')) => {
                let end = lower[j + 1..]
                    .find(q as char)
                    .map_or(tag.len(), |e| j + 1 + e);
                (j + 1, end)
            }
            _ => {
                let end = lower[j..]
                    .find(|c: char| c.is_ascii_whitespace() || c == '>')
                    .map_or(tag.len(), |e| j + e);
                (j, end)
            }
        };
        out.push_str(&tag[at..start]);
        out.push_str(&sane_css(&tag[start..end], name == "style"));
        at = end;
        i = end.max(i + 1);
    }
    out.push_str(&tag[at..]);
    out
}

/// `css` with numbers bigger than [`MOST_LENGTH`] cut down to it. In
/// style sheets and `style` attributes (`units`) only numbers with a unit
/// or `%` count, and none inside `url(...)`; in `width` and `height`
/// attributes, all.
fn sane_css(css: &str, units: bool) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut at = 0;
    let mut i = 0;
    while i < bytes.len() {
        if units && bytes.len() - i >= 4 && bytes[i..i + 4].eq_ignore_ascii_case(b"url(") {
            i = css[i..].find(')').map_or(bytes.len(), |e| i + e + 1);
            continue;
        }
        let before = i.checked_sub(1).map(|b| bytes[b]);
        let starts = bytes[i].is_ascii_digit()
            && !before.is_some_and(|b| b.is_ascii_alphanumeric() || b"#_.-/+".contains(&b));
        if !starts {
            i += 1;
            continue;
        }
        let mut j = i;
        while bytes.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if bytes.get(j) == Some(&b'.') && bytes.get(j + 1).is_some_and(u8::is_ascii_digit) {
            j += 1;
            while bytes.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
        }
        if matches!(bytes.get(j), Some(b'e' | b'E')) {
            let k = j + usize::from(matches!(bytes.get(j + 1), Some(b'+' | b'-'))) + 1;
            if bytes.get(k).is_some_and(u8::is_ascii_digit) {
                j = k;
                while bytes.get(j).is_some_and(u8::is_ascii_digit) {
                    j += 1;
                }
            }
        }
        let unit = bytes
            .get(j)
            .is_some_and(|&b| b == b'%' || b.is_ascii_alphabetic());
        let huge = css[i..j].parse::<f64>().is_ok_and(|v| v > MOST_LENGTH);
        if huge && (unit || !units) {
            out.push_str(&css[at..i]);
            out.push_str(&MOST_LENGTH.to_string());
            at = j;
        }
        i = j;
    }
    out.push_str(&css[at..]);
    out
}

/// `html` with each `<wbr>` (a place a long word may break) made a
/// zero-width space, which Blitz breaks at: it ignores the element, so
/// words split with it (a long error, a path) could not wrap. Copied text
/// drops the spaces again (see `select`).
pub(crate) fn word_break_opportunities(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find("<wbr") {
        let start = at + found;
        // `<wbr>`, `<wbr/>` or `<wbr />`, not `<wbrx>`.
        let rest = &lower[start + 4..];
        let end = rest
            .find('>')
            .filter(|&e| rest[..e].trim().trim_end_matches('/').trim().is_empty());
        out.push_str(&html[at..start]);
        match end {
            Some(e) => {
                out.push(crate::tables::BREAK);
                at = start + 4 + e + 1;
            }
            None => {
                out.push_str(&html[start..start + 4]);
                at = start + 4;
            }
        }
    }
    out.push_str(&html[at..]);
    out
}

/// The email as a page of its own for a web browser, when the renderer
/// cannot show it well. It gets no more than the reader allows: scripts,
/// forms, frames, remote style sheets and fonts never run or load, nor do
/// tracking pixels; remote images only with `allow_remote`. A content
/// security policy enforces that in the browser, and what it would block
/// anyway is taken out first.
pub fn for_browser(html: &str, allow_remote: bool) -> String {
    let images = if allow_remote {
        "data: https: http:"
    } else {
        "data:"
    };
    let policy = format!(
        "default-src 'none'; img-src {images}; style-src 'unsafe-inline'; \
         font-src data:; media-src data:; form-action 'none'; base-uri 'none'; \
         frame-src 'none'; frame-ancestors 'none'"
    );
    let head = format!(
        "<meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">\
         <meta name=\"referrer\" content=\"no-referrer\">"
    );
    let body = without_remote_styles(&crate::trackers::without(
        html,
        &crate::trackers::find(html),
    ));
    // The policy must come before anything that could load: right after a
    // doctype (which must stay first, or the page lays out in quirks mode).
    let trimmed = body.trim_start();
    let doctype = trimmed
        .get(..9)
        .is_some_and(|s| s.eq_ignore_ascii_case("<!doctype"));
    match trimmed.find('>').filter(|_| doctype) {
        Some(end) => format!("{}{head}{}", &trimmed[..=end], &trimmed[end + 1..]),
        None => format!("{head}{trimmed}"),
    }
}

/// Replaces `cid:` references with `data:` URLs for the message's inline
/// images, so they show without any network access.
pub fn inline_cid_images(html: &str, images: &[(String, String, Vec<u8>)]) -> String {
    use base64::Engine;
    let mut out = html.to_owned();
    for (content_id, mime, data) in images {
        let id = content_id.trim().trim_matches(['<', '>']);
        if id.is_empty() {
            continue;
        }
        let url = format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(data)
        );
        out = out.replace(&format!("cid:{id}"), &url);
    }
    out
}
