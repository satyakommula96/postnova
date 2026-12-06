// SPDX-License-Identifier: GPL-3.0-only

//! Autocrypt (Level 1): mail carries its sender's public key in an
//! `Autocrypt:` header, so people can write to each other encrypted
//! without trading keys first. Keys seen in incoming mail are kept (see
//! `Db::remember_autocrypt`) and only reach the keyring when the user
//! chooses to encrypt to that address; outgoing mail announces the
//! user's own key when they have one.

use base64::Engine;

/// A key announced in an `Autocrypt:` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announced {
    /// The address the key belongs to (lowercase).
    pub addr: String,
    /// The sender asked for encrypted replies (`prefer-encrypt=mutual`).
    pub mutual: bool,
    /// The OpenPGP public key, binary.
    pub keydata: Vec<u8>,
}

/// Reads one `Autocrypt:` header value. Per the specification, a header
/// with an attribute it does not know (one not starting with `_`), or
/// without `addr` or `keydata`, is ignored as a whole.
pub fn parse(value: &str) -> Option<Announced> {
    let mut addr = None;
    let mut mutual = false;
    let mut keydata = None;
    for attribute in value.split(';') {
        let attribute = attribute.trim();
        if attribute.is_empty() {
            continue;
        }
        let (name, val) = attribute.split_once('=')?;
        let (name, val) = (name.trim().to_ascii_lowercase(), val.trim());
        match name.as_str() {
            "addr" => addr = Some(val.to_ascii_lowercase()),
            "prefer-encrypt" => mutual = val.eq_ignore_ascii_case("mutual"),
            "keydata" => {
                let compact: String = val.chars().filter(|c| !c.is_whitespace()).collect();
                keydata = base64::engine::general_purpose::STANDARD
                    .decode(compact)
                    .ok();
            }
            n if n.starts_with('_') => {}
            _ => return None,
        }
    }
    let keydata = keydata.filter(|k| !k.is_empty())?;
    Some(Announced {
        addr: addr.filter(|a| a.contains('@'))?,
        mutual,
        keydata,
    })
}

/// The key a received message announces for its sender: exactly one
/// valid `Autocrypt:` header, for the single `From` address.
pub fn from_message(raw: &[u8]) -> Option<Announced> {
    let message = mail_parser::MessageParser::default().parse_headers(raw)?;
    let from = message.from()?;
    let mut senders = from.iter();
    let sender = senders.next()?.address()?.to_ascii_lowercase();
    if senders.next().is_some() {
        return None;
    }
    let mut found = message
        .header_values("Autocrypt")
        .filter_map(|v| v.as_text())
        .filter_map(parse)
        .filter(|a| a.addr == sender);
    let announced = found.next()?;
    found.next().is_none().then_some(announced)
}

/// The `Autocrypt:` header announcing `keydata` (binary) for `addr`,
/// folded for a mail header: the value as written after `Autocrypt: `.
pub fn header_value(addr: &str, keydata: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(keydata);
    let mut value = format!("addr={addr}; keydata=");
    for chunk in encoded.as_bytes().chunks(76) {
        value.push_str("\r\n ");
        value.push_str(std::str::from_utf8(chunk).unwrap_or_default());
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_are_read() {
        let a =
            parse("addr=Ada@Example.org; prefer-encrypt=mutual; keydata=AQID\r\n BAU=").unwrap();
        assert_eq!(a.addr, "ada@example.org");
        assert!(a.mutual);
        assert_eq!(a.keydata, [1, 2, 3, 4, 5]);
        // Unknown attributes starting with `_` are fine; others void it.
        assert!(parse("addr=a@x.org; _note=hi; keydata=AQID").is_some());
        assert!(parse("addr=a@x.org; type=99; keydata=AQID").is_none());
        assert!(parse("addr=a@x.org").is_none());
        assert!(parse("keydata=AQID").is_none());
        assert!(parse("addr=a@x.org; keydata=***").is_none());
    }

    #[test]
    fn only_the_senders_own_single_key_counts() {
        let mail = |headers: &str| format!("{headers}Subject: hi\r\n\r\nbody\r\n");
        let one = mail(
            "From: Ada <ada@example.org>\r\nAutocrypt: addr=ada@example.org; keydata=AQID\r\n",
        );
        assert_eq!(from_message(one.as_bytes()).unwrap().keydata, [1, 2, 3]);
        let other =
            mail("From: ada@example.org\r\nAutocrypt: addr=eve@example.org; keydata=AQID\r\n");
        assert_eq!(from_message(other.as_bytes()), None);
        let two = mail(
            "From: ada@example.org\r\nAutocrypt: addr=ada@example.org; keydata=AQID\r\nAutocrypt: addr=ada@example.org; keydata=BAU=\r\n",
        );
        assert_eq!(from_message(two.as_bytes()), None);
        assert_eq!(
            from_message(mail("From: ada@example.org\r\n").as_bytes()),
            None
        );
    }

    #[test]
    fn our_header_folds_and_reads_back() {
        let key: Vec<u8> = (0..=255).collect();
        let value = header_value("me@example.org", &key);
        assert!(value.lines().all(|l| l.len() <= 78), "{value}");
        let back = parse(&value).unwrap();
        assert_eq!(back.addr, "me@example.org");
        assert_eq!(back.keydata, key);
    }
}
