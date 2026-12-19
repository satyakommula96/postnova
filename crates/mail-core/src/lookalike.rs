// SPDX-License-Identifier: GPL-3.0-only

//! Look-alike domains. `pаypal.com` with a Cyrillic "а" reads as PayPal's
//! domain; shown as `xn--pypal-4ve.com`, as browsers show it, it does not.
//! A domain is shown as written when each of its parts is in one script
//! (or Latin with Chinese, Japanese or Korean) and is not made only of
//! letters that copy Latin ones; otherwise in its ASCII form.

use std::borrow::Cow;

use unicode_script::{Script, UnicodeScript};

/// Cyrillic and Greek letters that read as Latin ones: a part made only of
/// these (`арр`, `ехреrt`) passes for an English word.
const LIKE_LATIN: &str = "аввгеһіјкӏмнопԛрѕтуԝхсъыьѵѡԁԍҽοαικνρτυχεϲ";

/// Latin letters that copy plainer ones (a dotless i, a Latin alpha).
const ODD_LATIN: &str = "ıȷɑɡɩɪʟǀ";

/// An email address with its domain shown safely (see the module).
pub fn shown_address(email: &str) -> Cow<'_, str> {
    match email.rsplit_once('@') {
        Some((local, domain)) => match shown_domain(domain) {
            Cow::Borrowed(_) => Cow::Borrowed(email),
            Cow::Owned(domain) => Cow::Owned(format!("{local}@{domain}")),
        },
        None => Cow::Borrowed(email),
    }
}

/// A domain as written when it reads as itself, else its ASCII form.
pub fn shown_domain(domain: &str) -> Cow<'_, str> {
    if domain.is_ascii() || domain.split('.').all(reads_as_itself) {
        return Cow::Borrowed(domain);
    }
    match idna::domain_to_ascii(domain) {
        Ok(ascii) => Cow::Owned(ascii),
        // Not a valid domain name: show every character for what it is.
        Err(_) => Cow::Owned(domain.escape_unicode().to_string()),
    }
}

/// Whether one part of a domain can be shown as written.
fn reads_as_itself(label: &str) -> bool {
    if label.is_ascii() {
        return true;
    }
    let mut scripts: Vec<Script> = Vec::new();
    for c in label.chars() {
        if ODD_LATIN.contains(c) {
            return false;
        }
        match c.script() {
            // Digits and hyphens belong to every script; other shared
            // characters (dashes, dots, joining marks) are a disguise.
            Script::Common | Script::Inherited | Script::Unknown => {
                if !c.is_ascii() {
                    return false;
                }
            }
            script if !scripts.contains(&script) => scripts.push(script),
            _ => {}
        }
    }
    match scripts.as_slice() {
        [] => true,
        [Script::Cyrillic | Script::Greek] => !label
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-' || LIKE_LATIN.contains(c)),
        [_] => true,
        // Mixes that languages really use (Unicode's "highly restrictive").
        mix => {
            let cjk = |allowed: &[Script]| mix.iter().all(|s| allowed.contains(s));
            cjk(&[
                Script::Latin,
                Script::Han,
                Script::Hiragana,
                Script::Katakana,
            ]) || cjk(&[Script::Latin, Script::Han, Script::Bopomofo])
                || cjk(&[Script::Latin, Script::Han, Script::Hangul])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_alikes_are_shown_in_ascii() {
        // A Cyrillic "а" among Latin letters.
        assert_eq!(
            shown_address("security@pаypal.com"),
            "security@xn--pypal-4ve.com"
        );
        // Only letters that look Latin: "аррlе" would pass for Apple.
        assert!(shown_domain("аррӏе.com").starts_with("xn--"));
        assert!(shown_domain("ехаmрlе.org").starts_with("xn--"));
        // A dotless i.
        assert!(shown_domain("gıthub.com").starts_with("xn--"));
        // A dash that is not a hyphen.
        assert!(shown_domain("my‐bank.com").starts_with("xn--"));
    }

    #[test]
    fn real_names_in_other_scripts_stay_as_written() {
        for domain in [
            "example.org",
            "bücher.de",
            "münchen.de",
            "сбербанк.рф",
            "президент.рф",
            "例え.テスト",
            "日本語.jp",
            "한국.kr",
            "ελλάδα.gr",
            "xn--pypal-4ve.com",
        ] {
            assert_eq!(shown_domain(domain), domain);
        }
        assert_eq!(shown_address("no-at-sign"), "no-at-sign");
    }
}
