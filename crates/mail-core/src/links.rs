// SPDX-License-Identifier: GPL-3.0-only

//! Links from emails without what only tells the sender who clicked.

/// Query parameters that identify the click (campaign, ad or recipient)
/// and do nothing for the page itself. Matched without regard to case.
const TRACKING: &[&str] = &[
    // Ad and social networks.
    "fbclid",
    "gclid",
    "gclsrc",
    "dclid",
    "gbraid",
    "wbraid",
    "msclkid",
    "yclid",
    "twclid",
    "ttclid",
    "li_fat_id",
    "igshid",
    // Mailing services: Mailchimp, HubSpot, Marketo, Vero, Klaviyo,
    // Oracle Eloqua, Omeda.
    "mc_cid",
    "mc_eid",
    "_hsenc",
    "_hsmi",
    "__hstc",
    "__hssc",
    "__hsfp",
    "hsctatracking",
    "mkt_tok",
    "vero_id",
    "vero_conv",
    "_kx",
    "elqtrackid",
    "elqtrack",
    "elq",
    "elqcampaignid",
    "oly_anon_id",
    "oly_enc_id",
];

/// Whether a query parameter named `name` only tracks the click.
fn tracks(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    // utm_source, utm_medium, utm_campaign, ... (Google Analytics and
    // nearly every newsletter).
    name.starts_with("utm_") || TRACKING.contains(&name.as_str())
}

/// `link` without its tracking parameters, keeping the rest of the query
/// (in order, as written) and the fragment. Anything that is not an
/// http(s) URL, or has nothing to remove, comes back unchanged.
pub fn clean(link: &str) -> String {
    let lower = link.get(..8).unwrap_or(link).to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return link.to_owned();
    }
    let (before_fragment, fragment) = match link.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (link, None),
    };
    let Some((base, query)) = before_fragment.split_once('?') else {
        return link.to_owned();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or(pair);
            !pair.is_empty() && !tracks(name)
        })
        .collect();
    if kept.len() == query.split('&').filter(|p| !p.is_empty()).count() {
        return link.to_owned();
    }
    let mut out = base.to_owned();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracking_parameters_are_dropped() {
        assert_eq!(
            clean("https://shop.example/item?id=42&utm_source=news&utm_medium=email&fbclid=abc"),
            "https://shop.example/item?id=42"
        );
        assert_eq!(
            clean("https://example.org/post?UTM_Campaign=x&mc_eid=1#comments"),
            "https://example.org/post#comments"
        );
        assert_eq!(
            clean("http://example.org/?a=1&_hsenc=p2&b=&_hsmi=9&c=3"),
            "http://example.org/?a=1&b=&c=3"
        );
    }

    #[test]
    fn other_links_stay_as_written() {
        for link in [
            "https://example.org/search?q=utm_source&page=2",
            "https://example.org/path#utm_source=x",
            "https://example.org/plain",
            "mailto:a@example.org?subject=hi&utm_source=x",
            "https://example.org/?",
        ] {
            assert_eq!(clean(link), link);
        }
    }
}
