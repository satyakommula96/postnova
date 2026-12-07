// SPDX-License-Identifier: GPL-3.0-only

//! Contacts from the account's address books over CardDAV (RFC 6352): found
//! from `/.well-known/carddav` (RFC 6764), kept up to date with
//! `sync-collection` (RFC 6578), read with `addressbook-multiget`. Only
//! names and email addresses are kept, for address autocomplete.

use url::Url;

use crate::dav::{self, Dav};
use crate::error::{Error, Result};

/// Cards asked for in one `addressbook-multiget`.
const MULTIGET: usize = 100;

/// One card: its address on the server, its version, and who it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub href: String,
    pub etag: Option<String>,
    pub name: Option<String>,
    pub emails: Vec<String>,
}

/// What changed in an address book since its saved sync token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// New or changed cards.
    pub cards: Vec<Card>,
    /// Cards gone from the server.
    pub removed: Vec<String>,
    /// The token for next time.
    pub token: Option<String>,
    /// The book was listed in full (no token, or one not accepted): its
    /// cards not in `cards` or `kept` are gone.
    pub full: bool,
    /// After a full listing: cards the cache has as they are.
    pub kept: Vec<String>,
}

/// The name and email addresses on a vCard (3.0 or 4.0).
pub fn read_vcard(text: &str) -> (Option<String>, Vec<String>) {
    // Long lines are folded: a line starting with a space or tab goes on.
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.trim_end_matches('\r');
        match raw.strip_prefix([' ', '\t']) {
            Some(rest) if !lines.is_empty() => {
                if let Some(last) = lines.last_mut() {
                    last.push_str(rest);
                }
            }
            _ => lines.push(raw.to_owned()),
        }
    }
    let unescape = |v: &str| {
        let mut out = String::new();
        let mut chars = v.chars();
        while let Some(c) = chars.next() {
            match (c, chars.clone().next()) {
                ('\\', Some('n' | 'N')) => {
                    chars.next();
                    out.push(' ');
                }
                ('\\', Some(next)) => {
                    chars.next();
                    out.push(next);
                }
                _ => out.push(c),
            }
        }
        out.trim().to_owned()
    };
    let mut full_name = None;
    let mut structured = None;
    let mut emails = Vec::new();
    for line in &lines {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        // `item1.EMAIL;TYPE=work` → `EMAIL`.
        let property = key
            .split(';')
            .next()
            .unwrap_or_default()
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        match property.as_str() {
            "FN" if !value.trim().is_empty() => full_name = Some(unescape(value)),
            "N" => {
                // Family;Given;Additional;Prefix;Suffix
                let parts: Vec<String> = value.split(';').map(unescape).collect();
                let name = [parts.get(1), parts.first()]
                    .into_iter()
                    .flatten()
                    .filter(|p| !p.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !name.is_empty() {
                    structured = Some(name);
                }
            }
            "EMAIL" => {
                let email = unescape(value)
                    .trim_start_matches("mailto:")
                    .to_ascii_lowercase();
                if email.contains('@') && !emails.contains(&email) {
                    emails.push(email);
                }
            }
            _ => {}
        }
    }
    (full_name.or(structured), emails)
}

/// The web origin of the account's server: the JMAP server itself, or the
/// incoming server's host over HTTPS.
pub fn origin(config: &crate::config::AccountConfig) -> String {
    use crate::config::{Protocol, Security};
    let server = &config.imap;
    match (config.protocol, server.security) {
        (Protocol::Jmap, Security::None) => format!("http://{}:{}", server.host, server.port),
        (Protocol::Jmap, _) if server.port != 443 => {
            format!("https://{}:{}", server.host, server.port)
        }
        _ => format!("https://{}", server.host),
    }
}

/// Where to start looking: the account's own setting, or
/// `/.well-known/carddav` on its server (`origin`, `https://host[:port]`).
pub fn start_url(setting: Option<&str>, origin: &str) -> Result<Url> {
    let url = match setting {
        Some(url) => url.to_owned(),
        None => format!("{}/.well-known/carddav", origin.trim_end_matches('/')),
    };
    Url::parse(&url).map_err(|e| Error::Message(format!("bad CardDAV address {url}: {e}")))
}

const PROP_HOME: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">
  <d:prop><d:current-user-principal/><c:addressbook-home-set/></d:prop>
</d:propfind>"#;

const PROP_BOOKS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/></d:prop></d:propfind>"#;

/// The account's address books, from where discovery starts.
pub async fn address_books(dav: &Dav, start: &Url) -> Result<Vec<Url>> {
    let (at, found) = dav
        .multistatus("PROPFIND", start, "0", PROP_HOME.into())
        .await?;
    let first = |name: &str| {
        found
            .responses
            .iter()
            .find_map(|r| r.prop(name).and_then(|p| p.hrefs().into_iter().next()))
    };
    let home = match first("addressbook-home-set") {
        Some(home) => home,
        None => {
            let principal =
                first("current-user-principal").ok_or(Error::NotFound("CardDAV principal"))?;
            let url = dav::resolve(&at, &principal)?;
            let (_, found) = dav
                .multistatus("PROPFIND", &url, "0", PROP_HOME.into())
                .await?;
            found
                .responses
                .iter()
                .find_map(|r| {
                    r.prop("addressbook-home-set")
                        .and_then(|p| p.hrefs().into_iter().next())
                })
                .ok_or(Error::NotFound("CardDAV address books"))?
        }
    };
    let home = dav::resolve(&at, &home)?;
    let (at, listing) = dav
        .multistatus("PROPFIND", &home, "1", PROP_BOOKS.into())
        .await?;
    listing
        .responses
        .iter()
        .filter(|r| {
            r.prop("resourcetype")
                .is_some_and(|t| t.child("addressbook").is_some())
        })
        .map(|r| dav::resolve(&at, &r.href))
        .collect()
}

fn sync_body(token: Option<&str>) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:sync-collection xmlns:d="DAV:">
  <d:sync-token>{}</d:sync-token><d:sync-level>1</d:sync-level>
  <d:prop><d:getetag/></d:prop>
</d:sync-collection>"#,
        dav::escape(token.unwrap_or_default())
    )
}

/// What changed in `book` since `token` (everything without one), with the
/// changed cards downloaded. `known` gives the etag the cache holds for a
/// card, so unchanged ones are not downloaded again after a full listing.
pub async fn sync(
    dav: &Dav,
    book: &Url,
    token: Option<&str>,
    known: impl Fn(&str) -> Option<String>,
) -> Result<Changes> {
    let (found, full) = match dav.multistatus("REPORT", book, "1", sync_body(token)).await {
        Ok((_, found)) => (found, token.is_none()),
        // An expired or unknown token: list everything again.
        Err(Error::Dav(400 | 403 | 409 | 412)) if token.is_some() => {
            let (_, found) = dav
                .multistatus("REPORT", book, "1", sync_body(None))
                .await?;
            (found, true)
        }
        Err(e) => return Err(e),
    };
    let book_path = book.path().trim_end_matches('/');
    let mut changes = Changes {
        token: found.sync_token.clone(),
        full,
        ..Default::default()
    };
    let mut wanted = Vec::new();
    let mut unchanged = Vec::new();
    for r in &found.responses {
        let href = dav::resolve(book, &r.href)?.path().to_owned();
        if href.trim_end_matches('/') == book_path {
            continue; // the book itself
        }
        if r.status == Some(404) {
            changes.removed.push(href);
            continue;
        }
        let etag = r.prop("getetag").map(|e| e.text.trim().to_owned());
        if etag.is_some() && known(&href) == etag {
            unchanged.push(href);
        } else {
            wanted.push(href);
        }
    }
    for chunk in wanted.chunks(MULTIGET) {
        changes.cards.extend(multiget(dav, book, chunk).await?);
    }
    if full {
        changes.kept = unchanged;
    }
    Ok(changes)
}

async fn multiget(dav: &Dav, book: &Url, hrefs: &[String]) -> Result<Vec<Card>> {
    let list: String = hrefs
        .iter()
        .map(|h| format!("<d:href>{}</d:href>", dav::escape(h)))
        .collect();
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:addressbook-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">
  <d:prop><d:getetag/><c:address-data/></d:prop>{list}
</c:addressbook-multiget>"#
    );
    let (_, found) = dav.multistatus("REPORT", book, "1", body).await?;
    found
        .responses
        .iter()
        .filter(|r| r.status.is_none_or(|s| s < 300))
        .filter_map(|r| {
            let data = r.prop("address-data")?;
            Some((r, data))
        })
        .map(|(r, data)| {
            let (name, emails) = read_vcard(&data.text);
            Ok(Card {
                href: dav::resolve(book, &r.href)?.path().to_owned(),
                etag: r.prop("getetag").map(|e| e.text.trim().to_owned()),
                name,
                emails,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_addresses_from_a_vcard() {
        let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Lovelace;Ada;;;\r\nFN:Ada \r\n Lovelace\r\nEMAIL;TYPE=WORK:Ada@Analytical.example\r\nitem1.EMAIL:ada.home@example.net\r\nEMAIL:not-an-address\r\nEND:VCARD\r\n";
        let (name, emails) = read_vcard(card);
        assert_eq!(name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(emails, ["ada@analytical.example", "ada.home@example.net"]);
        // Without FN, the structured name.
        let (name, _) = read_vcard("BEGIN:VCARD\nN:Hopper;Grace;;;\nEND:VCARD\n");
        assert_eq!(name.as_deref(), Some("Grace Hopper"));
        let (name, _) = read_vcard("BEGIN:VCARD\nFN:Smith\\, John\nEND:VCARD\n");
        assert_eq!(name.as_deref(), Some("Smith, John"));
    }

    #[test]
    fn the_start_url() {
        assert_eq!(
            start_url(None, "https://mail.example.org")
                .unwrap()
                .as_str(),
            "https://mail.example.org/.well-known/carddav"
        );
        assert_eq!(
            start_url(Some("http://127.0.0.1:18080/dav/card/"), "x")
                .unwrap()
                .as_str(),
            "http://127.0.0.1:18080/dav/card/"
        );
    }
}
