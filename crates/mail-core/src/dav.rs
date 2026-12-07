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

/// An XML element: its local name, its text, and its children.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub text: String,
    pub children: Vec<Element>,
}

impl Element {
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
            XmlEvent::Start(e) => stack.push(Element {
                name: e.local_name().as_ref().to_owned(),
                ..Default::default()
            }),
            XmlEvent::Empty(e) => {
                let element = Element {
                    name: e.local_name().as_ref().to_owned(),
                    ..Default::default()
                };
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
        let method =
            Method::from_bytes(method.as_bytes()).map_err(|e| Error::Message(e.to_string()))?;
        let mut url = url.clone();
        for _ in 0..=MAX_REDIRECTS {
            let mut request = self
                .http
                .request(method.clone(), url.clone())
                .header(reqwest::header::AUTHORIZATION, &self.authorization);
            if let Some(depth) = depth {
                request = request.header("Depth", depth);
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
}

fn http_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        Error::Timeout
    } else {
        Error::Io(std::io::Error::other(e.to_string()))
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
