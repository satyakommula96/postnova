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

/// Photos larger than this are left out.
const MAX_PHOTO: usize = 512 * 1024;

/// One card: its address on the server, its version, and who it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub href: String,
    pub etag: Option<String>,
    pub name: Option<String>,
    pub emails: Vec<String>,
    /// The picture on the card (image file bytes), when it is in the card
    /// itself; pictures elsewhere on the web are not downloaded.
    pub photo: Option<Vec<u8>>,
}

/// What is read from a vCard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VCard {
    pub name: Option<String>,
    pub emails: Vec<String>,
    pub photo: Option<Vec<u8>>,
    /// Where the photo is when it is not in the card (Google's are).
    pub photo_url: Option<String>,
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

/// The name, email addresses and photo on a vCard (3.0 or 4.0).
pub fn read_vcard(text: &str) -> VCard {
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
    let mut photo = None;
    let mut photo_url = None;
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
            "PHOTO" if photo.is_none() && photo_url.is_none() => {
                photo = read_photo(key, value);
                if photo.is_none() {
                    photo_url = Some(unescape(value).trim().to_owned())
                        .filter(|v| v.starts_with("https://"));
                }
            }
            _ => {}
        }
    }
    VCard {
        name: full_name.or(structured),
        emails,
        photo,
        photo_url,
    }
}

/// A photo given in the card: `ENCODING=b` (vCard 3) or a `data:` URL
/// (vCard 4).
fn read_photo(key: &str, value: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    // Some servers escape the comma of a data URL (`base64\,`); base64
    // itself has no backslashes.
    let value = value.replace('\\', "");
    let encoded = match value.strip_prefix("data:") {
        Some(url) => url.split_once(";base64,")?.1,
        None if key.split(';').skip(1).any(|p| {
            p.eq_ignore_ascii_case("ENCODING=b") || p.eq_ignore_ascii_case("ENCODING=BASE64")
        }) =>
        {
            &value
        }
        None => return None,
    };
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let clean: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = engine.decode(clean).ok()?;
    (!bytes.is_empty() && bytes.len() <= MAX_PHOTO).then_some(bytes)
}

const PROP_HOME: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">
  <d:prop><d:current-user-principal/><c:addressbook-home-set/></d:prop>
</d:propfind>"#;

const PROP_BOOKS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/></d:prop></d:propfind>"#;

/// The account's address books, from where discovery starts.
pub async fn address_books(dav: &Dav, start: &Url) -> Result<Vec<Url>> {
    let home = dav
        .home_set(start, PROP_HOME, "addressbook-home-set")
        .await?;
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
            match dav.multistatus("REPORT", book, "1", sync_body(None)).await {
                Ok((_, found)) => (found, true),
                Err(Error::Dav(_)) => (list(dav, book).await?, true),
                Err(e) => return Err(e),
            }
        }
        // No sync-collection without a token (Google asks for a listing
        // first): list the book, and take its token for next time.
        Err(Error::Dav(400 | 403 | 405 | 501)) => (list(dav, book).await?, true),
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

const PROP_LIST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:getetag/><d:sync-token/></d:prop></d:propfind>"#;

/// Every card of a book with its etag, and the book's sync token, from a
/// plain listing.
async fn list(dav: &Dav, book: &Url) -> Result<dav::Multistatus> {
    let (_, mut found) = dav
        .multistatus("PROPFIND", book, "1", PROP_LIST.into())
        .await?;
    // The token is a property of the book itself here.
    let book_path = book.path().trim_end_matches('/');
    let token = found.responses.iter().find_map(|r| {
        let href = dav::resolve(book, &r.href).ok()?;
        (href.path().trim_end_matches('/') == book_path)
            .then(|| r.prop("sync-token").map(|t| t.text.trim().to_owned()))
            .flatten()
    });
    found.sync_token = found.sync_token.or(token).filter(|t| !t.is_empty());
    Ok(found)
}

/// Downloads the photos the cards only link to, a few at a time. One that
/// cannot be had is left out: the card still counts.
async fn fetch_photos(cards: &mut [(Card, Option<String>)]) {
    use futures::StreamExt;
    let Some(http) = crate::http::public_client() else {
        return;
    };
    let wanted: Vec<(usize, String)> = cards
        .iter()
        .enumerate()
        .filter(|(_, (card, _))| card.photo.is_none())
        .filter_map(|(i, (_, url))| Some((i, url.clone()?)))
        .collect();
    let fetched: Vec<(usize, Option<Vec<u8>>)> = futures::stream::iter(wanted)
        .map(|(i, url)| {
            let http = http.clone();
            async move { (i, fetch_photo(&http, &url).await) }
        })
        .buffer_unordered(6)
        .collect()
        .await;
    for (i, photo) in fetched {
        cards[i].0.photo = photo;
    }
}

/// One photo from the web: an image of at most [`MAX_PHOTO`] bytes.
async fn fetch_photo(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let url = reqwest::Url::parse(url).ok()?;
    if url.scheme() != "https" || !crate::http::is_public_url(&url) {
        return None;
    }
    let mut response = http.get(url).send().await.ok()?;
    let is_image = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|t| t.to_str().ok())
        .is_some_and(|t| t.starts_with("image/"));
    if !response.status().is_success() || !is_image {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_PHOTO {
            return None;
        }
    }
    (!bytes.is_empty()).then_some(bytes)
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
    let mut cards = found
        .responses
        .iter()
        .filter(|r| r.status.is_none_or(|s| s < 300))
        .filter_map(|r| {
            let data = r.prop("address-data")?;
            Some((r, data))
        })
        .map(|(r, data)| {
            let card = read_vcard(&data.text);
            Ok((
                Card {
                    href: dav::resolve(book, &r.href)?.path().to_owned(),
                    etag: r.prop("getetag").map(|e| e.text.trim().to_owned()),
                    name: card.name,
                    emails: card.emails,
                    photo: card.photo,
                },
                card.photo_url,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    fetch_photos(&mut cards).await;
    Ok(cards.into_iter().map(|(card, _)| card).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Credential;
    use crate::dav::serve;

    #[tokio::test]
    async fn a_book_without_a_first_sync_is_listed() {
        let book = serve("/book/", |method, body| match method {
            // Like Google: no sync-collection without a token.
            "REPORT" if body.contains("sync-collection") => (403, String::new()),
            "PROPFIND" => (
                207,
                r#"<d:multistatus xmlns:d="DAV:">
<d:response><d:href>/book/</d:href><d:propstat><d:prop><d:sync-token>tok-1</d:sync-token></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
<d:response><d:href>/book/ada.vcf</d:href><d:propstat><d:prop><d:getetag>"1"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
<d:response><d:href>/book/kept.vcf</d:href><d:propstat><d:prop><d:getetag>"7"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#
                    .into(),
            ),
            "REPORT" => (
                207,
                r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">
<d:response><d:href>/book/ada.vcf</d:href><d:propstat><d:prop><d:getetag>"1"</d:getetag><c:address-data>BEGIN:VCARD
FN:Ada Lovelace
EMAIL:ada@example.net
END:VCARD
</c:address-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#
                    .into(),
            ),
            _ => (405, String::new()),
        })
        .await;
        let dav = Dav::new("me", &Credential::Token("t".into())).unwrap();
        let known = |href: &str| (href == "/book/kept.vcf").then(|| "\"7\"".to_owned());
        let changes = sync(&dav, &book, None, known).await.unwrap();
        assert!(changes.full);
        assert_eq!(changes.token.as_deref(), Some("tok-1"));
        assert_eq!(changes.kept, ["/book/kept.vcf"]);
        assert_eq!(changes.cards.len(), 1);
        assert_eq!(changes.cards[0].emails, ["ada@example.net"]);
    }

    #[test]
    fn names_and_addresses_from_a_vcard() {
        let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Lovelace;Ada;;;\r\nFN:Ada \r\n Lovelace\r\nEMAIL;TYPE=WORK:Ada@Analytical.example\r\nitem1.EMAIL:ada.home@example.net\r\nEMAIL:not-an-address\r\nEND:VCARD\r\n";
        let read = read_vcard(card);
        assert_eq!(read.name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(
            read.emails,
            ["ada@analytical.example", "ada.home@example.net"]
        );
        assert_eq!(read.photo, None);
        // Without FN, the structured name.
        let read = read_vcard("BEGIN:VCARD\nN:Hopper;Grace;;;\nEND:VCARD\n");
        assert_eq!(read.name.as_deref(), Some("Grace Hopper"));
        let read = read_vcard("BEGIN:VCARD\nFN:Smith\\, John\nEND:VCARD\n");
        assert_eq!(read.name.as_deref(), Some("Smith, John"));
    }

    #[test]
    fn photos_in_the_card() {
        // "PNGDATA" in base64, folded, without padding (vCard 3).
        let v3 = "BEGIN:VCARD\r\nPHOTO;ENCODING=b;TYPE=PNG:UE5HR\r\n EFUQQ\r\nEND:VCARD\r\n";
        assert_eq!(read_vcard(v3).photo.as_deref(), Some(&b"PNGDATA"[..]));
        let v4 = "BEGIN:VCARD\nVERSION:4.0\nPHOTO:data:image/png;base64,UE5HREFUQQ==\nEND:VCARD\n";
        assert_eq!(read_vcard(v4).photo.as_deref(), Some(&b"PNGDATA"[..]));
        // As Stalwart gives it back.
        let escaped =
            "BEGIN:VCARD\nPHOTO;TYPE=PNG:data:image/png;base64\\,UE5HREFUQQ==\nEND:VCARD\n";
        assert_eq!(read_vcard(escaped).photo.as_deref(), Some(&b"PNGDATA"[..]));
        // A picture on the web is fetched later, over HTTPS only.
        let web = "BEGIN:VCARD\nPHOTO;VALUE=uri:https://example.org/me.jpg\nEND:VCARD\n";
        let web = read_vcard(web);
        assert_eq!(web.photo, None);
        assert_eq!(web.photo_url.as_deref(), Some("https://example.org/me.jpg"));
        // As Google gives it (vCard 3, no VALUE).
        let google = "BEGIN:VCARD\r\nVERSION:3.0\r\nPHOTO:https://lh3.googleusercontent.com/contacts/A\r\n B=s100\r\nEND:VCARD\r\n";
        assert_eq!(
            read_vcard(google).photo_url.as_deref(),
            Some("https://lh3.googleusercontent.com/contacts/AB=s100")
        );
        let plain = "BEGIN:VCARD\nPHOTO;VALUE=uri:http://example.org/me.jpg\nEND:VCARD\n";
        assert_eq!(read_vcard(plain).photo_url, None);
        assert_eq!(read_vcard(v4).photo_url, None);
    }
}
