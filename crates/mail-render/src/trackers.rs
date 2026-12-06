// SPDX-License-Identifier: GPL-3.0-only

//! Tracking pixels: remote images that exist only to tell the sender the
//! email was opened (when, how often, roughly where). They are found
//! before the email is parsed and never downloaded, even when remote
//! images are allowed, and the reader says who wanted to know.

use std::collections::HashSet;

/// What the email's tracking pixels are.
#[derive(Debug, Default, Clone)]
pub(crate) struct Trackers {
    /// Their URLs, as the loader is asked for them.
    pub(crate) urls: HashSet<String>,
    /// Who placed them: one entry per site, in order of appearance.
    pub(crate) sites: Vec<String>,
}

/// Paths of the open-tracking endpoints of common mailing services.
const TRACKING_PATHS: &[&str] = &[
    "/track/open",
    "/trk/open",
    "/wf/open",
    "/open.php",
    "/open.aspx",
    "/open.gif",
    "/email/open",
    "/mail/open",
    "/pixel.gif",
    "/pixel.png",
    "/tracking/pixel",
    "/openpixel",
];

/// The tracking pixels among the email's remote images.
pub(crate) fn find(html: &str) -> Trackers {
    let mut found = Trackers::default();
    let lower = html.to_ascii_lowercase();
    let mut at = 0;
    while let Some(i) = lower[at..].find("<img") {
        let start = at + i;
        let Some(len) = tag_len(&html[start..]) else {
            break;
        };
        at = start + len;
        let attrs = attributes(&html[start + 4..start + len]);
        let get = |name: &str| {
            attrs
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        };
        let Some(src) = get("src").map(decode_entities) else {
            continue;
        };
        let Ok(url) = reqwest::Url::parse(src.trim()) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        let tiny = |v: Option<&str>| v.and_then(px).is_some_and(|n| n <= 3.0);
        let zero = |v: Option<&str>| v.and_then(px).is_some_and(|n| n == 0.0);
        let style = get("style")
            .unwrap_or("")
            .to_ascii_lowercase()
            .replace(' ', "");
        let style_size = |prop: &str| {
            style
                .split(';')
                .find_map(|d| d.strip_prefix(&format!("{prop}:")))
                .and_then(px)
        };
        let small = |s: Option<f32>| s.is_some_and(|n| n <= 3.0);
        let path = url.path().to_ascii_lowercase();
        let is_tracker = (tiny(get("width")) && tiny(get("height")))
            || zero(get("width"))
            || zero(get("height"))
            || (small(style_size("width")) && small(style_size("height")))
            || style.contains("display:none")
            || style.contains("visibility:hidden")
            || TRACKING_PATHS.iter().any(|p| path.contains(p));
        if !is_tracker {
            continue;
        }
        if let Some(host) = url.host_str() {
            let site = site_of(host);
            if !found.sites.contains(&site) {
                found.sites.push(site);
            }
        }
        found.urls.insert(url.to_string());
    }
    found
}

/// `html` without the `<img>` tags of the tracking pixels in `found`.
pub(crate) fn without(html: &str, found: &Trackers) -> String {
    if found.urls.is_empty() {
        return html.to_owned();
    }
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while let Some(i) = lower[at..].find("<img") {
        let start = at + i;
        let Some(len) = tag_len(&html[start..]) else {
            break;
        };
        let attrs = attributes(&html[start + 4..start + len]);
        let src = attrs
            .iter()
            .find(|(n, _)| n == "src")
            .and_then(|(_, v)| reqwest::Url::parse(decode_entities(v).trim()).ok());
        out.push_str(&html[at..start]);
        if !src.is_some_and(|u| found.urls.contains(u.as_str())) {
            out.push_str(&html[start..start + len]);
        }
        at = start + len;
    }
    out.push_str(&html[at..]);
    out
}

/// Length of the tag at the start of `s`, up to and including its `>`
/// (one inside a quoted attribute value does not count).
fn tag_len(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(i + 1),
            _ => {}
        }
    }
    None
}

/// A tag's attributes as (lowercase name, value).
fn attributes(tag: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let chars: Vec<char> = tag.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == '/') {
            i += 1;
        }
        let name_start = i;
        while i < chars.len() && !chars[i].is_whitespace() && !matches!(chars[i], '=' | '>' | '/') {
            i += 1;
        }
        let name: String = chars[name_start..i]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() && matches!(chars[i], '"' | '\'') {
                let q = chars[i];
                i += 1;
                while i < chars.len() && chars[i] != q {
                    value.push(chars[i]);
                    i += 1;
                }
                i += 1;
            } else {
                while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '>' {
                    value.push(chars[i]);
                    i += 1;
                }
            }
        }
        if name.is_empty() {
            i += 1;
        } else {
            out.push((name, value));
        }
    }
    out
}

/// The entities an attribute value commonly carries in a URL.
fn decode_entities(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&#38;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// A length in pixels: `1`, `1px`, `0.5px`.
fn px(value: &str) -> Option<f32> {
    let v = value.trim().trim_end_matches("!important").trim();
    v.strip_suffix("px").unwrap_or(v).trim().parse().ok()
}

/// The site a host belongs to, as people know it: `open.mailer.example.com`
/// is `example.com`, `track.shop.co.uk` is `shop.co.uk`.
fn site_of(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
        return host;
    }
    let labels: Vec<&str> = host.split('.').collect();
    // Two-letter country domains often register under a short second
    // level (co.uk, com.au, co.jp).
    let keep = match labels.as_slice() {
        [.., second, tld] if tld.len() == 2 && second.len() <= 3 => 3,
        _ => 2,
    };
    labels[labels.len().saturating_sub(keep)..].join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracking_pixels_are_found() {
        let html = r#"<p>Hi</p>
            <img src="https://open.mailer.example.com/o/abc.gif" width="1" height="1" alt="">
            <img style="display: none" src="https://t.news.shop.co.uk/x?id=1&amp;u=2">
            <IMG SRC='https://list.example.net/track/open.php?u=9' border=0>
            <img src="https://img.example.org/a.png" style="width:1px;height:1px">
            <img src="https://cdn.example.com/hero.jpg" width="600" height="300">
            <img src="https://cdn.example.com/spacer.gif" width="20" height="1">
            <img src="cid:logo" width="1" height="1">"#;
        let t = find(html);
        assert_eq!(
            t.sites,
            ["example.com", "shop.co.uk", "example.net", "example.org"]
        );
        assert_eq!(t.urls.len(), 4);
        assert!(t.urls.contains("https://t.news.shop.co.uk/x?id=1&u=2"));
        assert!(
            !t.urls
                .iter()
                .any(|u| u.contains("hero") || u.contains("spacer"))
        );
    }

    #[test]
    fn tracking_pixels_can_be_taken_out() {
        let html = r#"<p>a</p><img src="https://t.example.com/open.gif" width=1 height=1><img src="https://cdn.example.com/hero.jpg"><p>b</p>"#;
        assert_eq!(
            without(html, &find(html)),
            r#"<p>a</p><img src="https://cdn.example.com/hero.jpg"><p>b</p>"#
        );
    }

    #[test]
    fn a_greater_than_sign_in_an_attribute_ends_no_tag() {
        let t = find(r#"<img alt="a > b" src="https://x.example.com/p.gif" width=0>"#);
        assert_eq!(t.sites, ["example.com"]);
    }
}
