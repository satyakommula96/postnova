// SPDX-License-Identifier: GPL-3.0-only

//! WebDAV basics shared by CardDAV and CalDAV: requests that follow
//! redirects without changing their method, and `multistatus` answers read
//! into a small tree of elements (namespaces dropped; the names DAV uses do
//! not clash).

use std::time::Duration;

use base64::Engine;
use quick_xml::Reader;
use quick_xml::events::Event as XmlEvent;
use reqwest::{Method, StatusCode};
use url::Url;

use crate::error::{Error, Result};
use crate::imap::Credential;

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 5;

/// An XML element: its local name, its attributes, its text, and its
/// children.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Element>,
}

impl Element {
    /// The value of an attribute (by local name).
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The first child with this name.
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }

    /// The text of the `href` children.
    pub fn hrefs(&self) -> Vec<String> {
        self.children
            .iter()
            .filter(|c| c.name == "href")
            .map(|c| c.text.trim().to_owned())
            .collect()
    }

    /// Every element of this name in the tree, this one included.
    pub fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a Element>) {
        if self.name == name {
            out.push(self);
        }
        for c in &self.children {
            c.find_all(name, out);
        }
    }
}

/// Parses an XML document into its root element.
pub fn parse(xml: &[u8]) -> Result<Element> {
    let mut reader = Reader::from_reader(xml);
    let mut stack: Vec<Element> = vec![Element::default()];
    let mut buf = Vec::new();
    let bad = |e: &dyn std::fmt::Display| Error::Message(format!("unreadable DAV answer: {e}"));
    loop {
        match reader.read_event_into(&mut buf).map_err(|e| bad(&e))? {
            XmlEvent::Start(e) => stack.push(element(&e)),
            XmlEvent::Empty(e) => {
                let element = element(&e);
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(element);
                }
            }
            XmlEvent::End(_) => {
                if stack.len() > 1 {
                    let done = stack.pop().unwrap_or_default();
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(done);
                    }
                }
            }
            XmlEvent::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.xml10_content());
                }
            }
            XmlEvent::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.into_inner());
                }
            }
            XmlEvent::GeneralRef(r) => {
                let name = r.xml10_content().into_owned();
                let resolved = match name.as_str() {
                    "quot" => Some('"'),
                    "amp" => Some('&'),
                    "apos" => Some('\''),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    _ => r.resolve_char_ref().ok().flatten(),
                };
                if let (Some(c), Some(top)) = (resolved, stack.last_mut()) {
                    top.text.push(c);
                }
            }
            XmlEvent::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    stack
        .into_iter()
        .next()
        .and_then(|root| root.children.into_iter().next())
        .ok_or_else(|| bad(&"empty document"))
}

fn element(e: &quick_xml::events::BytesStart<'_>) -> Element {
    let attributes = e
        .attributes()
        .flatten()
        .filter_map(|a| {
            let value = a
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()?
                .into_owned();
            Some((a.key.local_name().as_ref().to_owned(), value))
        })
        .collect();
    Element {
        name: e.local_name().as_ref().to_owned(),
        attributes,
        ..Default::default()
    }
}

/// One `response` of a `multistatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub href: String,
    /// The response's own status (`404` for something gone), if given.
    pub status: Option<u16>,
    /// The properties found (from the `200` propstats).
    pub props: Vec<Element>,
}

impl Response {
    pub fn prop(&self, name: &str) -> Option<&Element> {
        self.props.iter().find(|p| p.name == name)
    }
}

/// A `multistatus` answer: its responses and its sync token, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Multistatus {
    pub responses: Vec<Response>,
    pub sync_token: Option<String>,
}

fn status_code(text: &str) -> Option<u16> {
    text.split_whitespace().nth(1)?.parse().ok()
}

pub fn multistatus(root: &Element) -> Multistatus {
    let responses = root
        .children
        .iter()
        .filter(|c| c.name == "response")
        .filter_map(|r| {
            let href = r.child("href")?.text.trim().to_owned();
            let status = r.child("status").and_then(|s| status_code(&s.text));
            let props = r
                .children
                .iter()
                .filter(|p| p.name == "propstat")
                .filter(|p| {
                    p.child("status")
                        .and_then(|s| status_code(&s.text))
                        .is_none_or(|c| (200..300).contains(&c))
                })
                .filter_map(|p| p.child("prop"))
                .flat_map(|p| p.children.iter().cloned())
                .collect();
            Some(Response {
                href,
                status,
                props,
            })
        })
        .collect();
    Multistatus {
        responses,
        sync_token: root.child("sync-token").map(|t| t.text.trim().to_owned()),
    }
}

/// A signed-in DAV client for one account.
pub struct Dav {
    http: reqwest::Client,
    authorization: String,
}

impl Dav {
    pub fn new(username: &str, credential: &Credential) -> Result<Self> {
        let http = crate::http::dav_client(TIMEOUT)
            .ok_or_else(|| Error::Tls("could not set up HTTPS".into()))?;
        let authorization = match credential {
            Credential::Password(password) => format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"))
            ),
            Credential::Token(token) => format!("Bearer {token}"),
        };
        Ok(Self {
            http,
            authorization,
        })
    }

    /// Sends a request, following redirects with the same method and body
    /// (reqwest would turn a PROPFIND into a GET). Returns where it ended,
    /// the status and the body.
    pub async fn request(
        &self,
        method: &str,
        url: &Url,
        depth: Option<&str>,
        body: Option<(&str, String)>,
    ) -> Result<(Url, StatusCode, Vec<u8>)> {
        let headers: Vec<(&str, &str)> = depth.map(|d| ("Depth", d)).into_iter().collect();
        self.request_with(method, url, &headers, body).await
    }

    /// [`Self::request`] with headers of its own (`If-Match`, `Depth`…).
    pub async fn request_with(
        &self,
        method: &str,
        url: &Url,
        headers: &[(&str, &str)],
        body: Option<(&str, String)>,
    ) -> Result<(Url, StatusCode, Vec<u8>)> {
        let method =
            Method::from_bytes(method.as_bytes()).map_err(|e| Error::Message(e.to_string()))?;
        let mut url = url.clone();
        for _ in 0..=MAX_REDIRECTS {
            let mut request = self
                .http
                .request(method.clone(), url.clone())
                .header(reqwest::header::AUTHORIZATION, &self.authorization);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            if let Some((kind, body)) = &body {
                request = request
                    .header(reqwest::header::CONTENT_TYPE, *kind)
                    .body(body.clone());
            }
            let response = request.send().await.map_err(http_error)?;
            let status = response.status();
            if status.is_redirection()
                && let Some(location) = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|l| l.to_str().ok())
            {
                let mut next = url
                    .join(location)
                    .map_err(|e| Error::Message(format!("bad redirect: {e}")))?;
                // Never send a password in the URL itself.
                let _ = next.set_username("");
                let _ = next.set_password(None);
                url = next;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(Error::Auth("the server refused the login".into()));
            }
            let bytes = response.bytes().await.map_err(http_error)?;
            return Ok((url, status, bytes.to_vec()));
        }
        Err(Error::Message("too many redirects".into()))
    }

    /// The server's DAV classes for `url` (its `DAV` header, from OPTIONS):
    /// `calendar-auto-schedule` means it sends invitations itself.
    pub async fn classes(&self, url: &Url) -> Result<String> {
        let response = self
            .http
            .request(Method::OPTIONS, url.clone())
            .header(reqwest::header::AUTHORIZATION, &self.authorization)
            .send()
            .await
            .map_err(http_error)?;
        Ok(response
            .headers()
            .get_all("DAV")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>()
            .join(","))
    }

    /// A PROPFIND or REPORT whose answer must be a `multistatus`.
    pub async fn multistatus(
        &self,
        method: &str,
        url: &Url,
        depth: &str,
        body: String,
    ) -> Result<(Url, Multistatus)> {
        let (url, status, bytes) = self
            .request(
                method,
                url,
                Some(depth),
                Some(("application/xml; charset=utf-8", body)),
            )
            .await?;
        if status != StatusCode::MULTI_STATUS {
            return Err(Error::Dav(status.as_u16()));
        }
        Ok((url, multistatus(&parse(&bytes)?)))
    }

    /// The collection holding the user's address books or calendars: the
    /// `home` property (`addressbook-home-set`, `calendar-home-set`) of the
    /// principal, found from `start`. `propfind` asks for it and for
    /// `current-user-principal`.
    pub async fn home_set(&self, start: &Url, propfind: &str, home: &str) -> Result<Url> {
        let (at, found) = self
            .multistatus("PROPFIND", start, "0", propfind.into())
            .await?;
        let first = |found: &Multistatus, name: &str| {
            found
                .responses
                .iter()
                .find_map(|r| r.prop(name).and_then(|p| p.hrefs().into_iter().next()))
        };
        if let Some(href) = first(&found, home) {
            return resolve(&at, &href);
        }
        let principal =
            first(&found, "current-user-principal").ok_or(Error::NotFound("DAV principal"))?;
        let url = resolve(&at, &principal)?;
        let (at, found) = self
            .multistatus("PROPFIND", &url, "0", propfind.into())
            .await?;
        let href = first(&found, home).ok_or(Error::NotFound("DAV home collection"))?;
        resolve(&at, &href)
    }
}

fn http_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        Error::Timeout
    } else {
        Error::Io(std::io::Error::other(e.to_string()))
    }
}

/// The web origin of the account's server: the incoming server's host over
/// HTTPS.
pub fn origin(config: &crate::config::AccountConfig) -> String {
    format!("https://{}", config.imap.host)
}

/// Where discovery starts: the account's own setting, or
/// `/.well-known/<service>` (RFC 6764) on its server (`origin`,
/// `https://host[:port]`).
pub fn start_url(setting: Option<&str>, origin: &str, service: &str) -> Result<Url> {
    let url = match setting {
        Some(url) => url.to_owned(),
        None => format!("{}/.well-known/{service}", origin.trim_end_matches('/')),
    };
    Url::parse(&url).map_err(|e| Error::Message(format!("bad {service} address {url}: {e}")))
}

/// Which DAV service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Service {
    /// Address books.
    CardDav,
    /// Calendars.
    CalDav,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::CardDav => "carddav",
            Self::CalDav => "caldav",
        }
    }
}

/// Whether the account's address books or calendars are only looked for
/// at a guess: `/.well-known/…` on its mail server, with no address of its
/// own and no provider Postnova knows. Many mail servers have none.
pub fn guessed(config: &crate::config::AccountConfig, service: Service) -> bool {
    let setting = match service {
        Service::CardDav => config.carddav.as_deref(),
        Service::CalDav => config.caldav.as_deref(),
    };
    setting.is_none() && crate::config::preset_for_server(&config.imap.host).is_none()
}

/// Where to look for an account's address books or calendars: its own
/// setting; else its provider's server, when it is one Postnova knows;
/// else `/.well-known/…` on the account's own server. `None` for a known
/// provider without one Postnova can use with the mail login (Gmail's
/// needs other OAuth permissions).
pub fn account_start(
    config: &crate::config::AccountConfig,
    service: Service,
) -> Option<Result<Url>> {
    let setting = match service {
        Service::CardDav => config.carddav.as_deref(),
        Service::CalDav => config.caldav.as_deref(),
    };
    if setting.is_some() {
        return Some(start_url(setting, "", service.name()));
    }
    match crate::config::preset_for_server(&config.imap.host) {
        Some(preset) => {
            if preset.dav_needs_oauth && !config.auth.is_oauth() {
                return None;
            }
            let url = match service {
                Service::CardDav => preset.carddav,
                Service::CalDav => preset.caldav,
            }?;
            // The address as one path segment (`@` and all kept safe).
            let email: String =
                url::form_urlencoded::byte_serialize(config.email.trim().as_bytes()).collect();
            let url = url.replace("{email}", &email);
            Some(start_url(Some(&url), "", service.name()))
        }
        None => Some(start_url(None, &origin(config), service.name())),
    }
}

/// `href` (usually an absolute path) as a URL on the server of `base`.
pub fn resolve(base: &Url, href: &str) -> Result<Url> {
    base.join(href)
        .map_err(|e| Error::Message(format!("bad DAV address {href}: {e}")))
}

/// Escapes text for an XML document.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_escaped_for_xml() {
        assert_eq!(
            escape(r#"<a & 'b' "c">"#),
            "&lt;a &amp; &apos;b&apos; &quot;c&quot;&gt;"
        );
    }

    #[test]
    fn a_multistatus_is_read() {
        let xml = br#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:" xmlns:B="urn:ietf:params:xml:ns:carddav"><D:response><D:href>/dav/card/a/ada.vcf</D:href><D:propstat><D:prop><D:getetag>&quot;22&quot;</D:getetag><B:address-data><![CDATA[BEGIN:VCARD
END:VCARD
]]></B:address-data></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat><D:propstat><D:prop><D:displayname/></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat></D:response><D:response><D:href>/dav/card/a/gone.vcf</D:href><D:status>HTTP/1.1 404 Not Found</D:status></D:response><D:sync-token>urn:x:3</D:sync-token></D:multistatus>"#;
        let m = multistatus(&parse(xml).unwrap());
        assert_eq!(m.sync_token.as_deref(), Some("urn:x:3"));
        assert_eq!(m.responses.len(), 2);
        let ada = &m.responses[0];
        assert_eq!(ada.href, "/dav/card/a/ada.vcf");
        assert_eq!(ada.prop("getetag").unwrap().text, "\"22\"");
        assert!(
            ada.prop("address-data")
                .unwrap()
                .text
                .starts_with("BEGIN:VCARD")
        );
        assert!(
            ada.prop("displayname").is_none(),
            "404 propstats are left out"
        );
        assert_eq!(m.responses[1].status, Some(404));
    }

    #[test]
    fn attributes_are_kept() {
        let xml = br#"<s xmlns:C="urn:ietf:params:xml:ns:caldav"><C:comp name="VEVENT"/><C:comp name="V&amp;T"></C:comp></s>"#;
        let root = parse(xml).unwrap();
        let names: Vec<_> = root
            .children
            .iter()
            .filter_map(|c| c.attribute("name"))
            .collect();
        assert_eq!(names, ["VEVENT", "V&T"]);
    }

    #[test]
    fn where_an_accounts_books_and_calendars_are() {
        let start = |email: &str, host: &str, service| {
            let mut config = crate::config::guess_config("Me", email);
            config.imap.host = host.into();
            account_start(&config, service).map(|u| u.unwrap().to_string())
        };
        // The provider's own server, custom domains too.
        assert_eq!(
            start("me@mydomain.example", "imap.fastmail.com", Service::CardDav).as_deref(),
            Some("https://carddav.fastmail.com/.well-known/carddav")
        );
        assert_eq!(
            start("me@icloud.com", "imap.mail.me.com", Service::CalDav).as_deref(),
            Some("https://caldav.icloud.com/.well-known/caldav")
        );
        // A provider without one.
        assert_eq!(
            start("me@gmail.com", "imap.gmail.com", Service::CardDav),
            None
        );
        // Anyone else: the account's own server.
        assert_eq!(
            start("me@example.org", "mail.example.org", Service::CalDav).as_deref(),
            Some("https://mail.example.org/.well-known/caldav")
        );
        // The account's own setting wins.
        let mut config = crate::config::guess_config("Me", "me@gmail.com");
        config.imap.host = "imap.gmail.com".into();
        config.carddav = Some("https://dav.example.net/".into());
        assert_eq!(
            account_start(&config, Service::CardDav)
                .unwrap()
                .unwrap()
                .as_str(),
            "https://dav.example.net/"
        );
    }

    #[test]
    fn the_start_url() {
        assert_eq!(
            start_url(None, "https://mail.example.org", "caldav")
                .unwrap()
                .as_str(),
            "https://mail.example.org/.well-known/caldav"
        );
        assert_eq!(
            start_url(Some("http://127.0.0.1:18080/dav/card/"), "x", "carddav")
                .unwrap()
                .as_str(),
            "http://127.0.0.1:18080/dav/card/"
        );
    }
}

#[cfg(test)]
pub use test_server::serve;

#[cfg(test)]
mod test_server {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use url::Url;

    /// For tests: a one-request-per-connection HTTP server: `answer` gets the method
    /// and body and gives the status and body.
    pub async fn serve(path: &str, answer: fn(&str, &str) -> (u16, String)) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut read = Vec::new();
                let mut buf = [0; 4096];
                let (head, body) = loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    read.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&read).into_owned();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if read.len() >= end + 4 + length {
                            break (text[..end].to_owned(), text[end + 4..].to_owned());
                        }
                    }
                };
                let method = head.split(' ').next().unwrap_or_default();
                let (status, reply) = answer(method, &body);
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap()
    }
}
