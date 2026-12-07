// SPDX-License-Identifier: GPL-3.0-only

//! The user's calendars over CalDAV (RFC 4791), found from
//! `/.well-known/caldav` (RFC 6764). For now just enough to put a meeting
//! the user answered into their calendar, or take it out again.

use url::Url;

use crate::dav::{self, Dav};
use crate::error::{Error, Result};

const PROP_HOME: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop><d:current-user-principal/><c:calendar-home-set/></d:prop>
</d:propfind>"#;

const PROP_CALENDARS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop><d:resourcetype/><c:supported-calendar-component-set/></d:prop>
</d:propfind>"#;

/// The user's calendars that hold events, from where discovery starts.
pub async fn calendars(dav: &Dav, start: &Url) -> Result<Vec<Url>> {
    let home = dav.home_set(start, PROP_HOME, "calendar-home-set").await?;
    let (at, listing) = dav
        .multistatus("PROPFIND", &home, "1", PROP_CALENDARS.into())
        .await?;
    listing
        .responses
        .iter()
        .filter(|r| {
            r.prop("resourcetype")
                .is_some_and(|t| t.child("calendar").is_some())
        })
        // Without the property, a calendar takes every kind (RFC 4791 5.2.3).
        .filter(|r| {
            r.prop("supported-calendar-component-set")
                .is_none_or(|set| {
                    set.children
                        .iter()
                        .any(|c| c.attribute("name") == Some("VEVENT"))
                })
        })
        .map(|r| dav::resolve(&at, &r.href))
        .collect()
}

/// Where an event is kept, and its version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub url: Url,
    pub etag: Option<String>,
}

fn query_body(uid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop><d:getetag/><c:calendar-data/></d:prop>
  <c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT">
    <c:prop-filter name="UID"><c:text-match collation="i;octet">{}</c:text-match></c:prop-filter>
  </c:comp-filter></c:comp-filter></c:filter>
</c:calendar-query>"#,
        dav::escape(uid)
    )
}

/// The event with this UID in any of `calendars`, if there is one.
pub async fn find_event(dav: &Dav, calendars: &[Url], uid: &str) -> Result<Option<Stored>> {
    for calendar in calendars {
        let (_, found) = dav
            .multistatus("REPORT", calendar, "1", query_body(uid))
            .await?;
        for r in &found.responses {
            // `text-match` finds the UID within longer ones too.
            let same = r.prop("calendar-data").is_some_and(|data| {
                crate::calendar::Invite::parse(&data.text).is_some_and(|e| e.uid == uid)
            });
            if same && r.status.is_none_or(|s| s < 300) {
                return Ok(Some(Stored {
                    url: dav::resolve(calendar, &r.href)?,
                    etag: r.prop("getetag").map(|e| e.text.trim().to_owned()),
                }));
            }
        }
    }
    Ok(None)
}

/// A file name for a new event: the UID with only safe characters.
fn file_name(uid: &str) -> String {
    let safe: String = uid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{safe}.ics")
}

fn check(status: reqwest::StatusCode) -> Result<()> {
    if status.is_success() {
        Ok(())
    } else {
        Err(Error::Dav(status.as_u16()))
    }
}

/// Puts the event `ics` (with this UID) into the user's calendar: over the
/// copy already there, or as a new event in the first of `calendars`.
pub async fn put_event(dav: &Dav, calendars: &[Url], uid: &str, ics: String) -> Result<Url> {
    let body = Some(("text/calendar; charset=utf-8", ics));
    match find_event(dav, calendars, uid).await? {
        Some(stored) => {
            let headers: Vec<(&str, &str)> = stored
                .etag
                .as_deref()
                .map(|etag| ("If-Match", etag))
                .into_iter()
                .collect();
            let (_, status, _) = dav.request_with("PUT", &stored.url, &headers, body).await?;
            check(status)?;
            Ok(stored.url)
        }
        None => {
            let calendar = calendars.first().ok_or(Error::NotFound("calendar"))?;
            let url = dav::resolve(calendar, &file_name(uid))?;
            let (_, status, _) = dav
                .request_with("PUT", &url, &[("If-None-Match", "*")], body)
                .await?;
            check(status)?;
            Ok(url)
        }
    }
}

/// Takes the event with this UID out of the user's calendar; `false` when
/// it was not there.
pub async fn remove_event(dav: &Dav, calendars: &[Url], uid: &str) -> Result<bool> {
    let Some(stored) = find_event(dav, calendars, uid).await? else {
        return Ok(false);
    };
    let headers: Vec<(&str, &str)> = stored
        .etag
        .as_deref()
        .map(|etag| ("If-Match", etag))
        .into_iter()
        .collect();
    let (_, status, _) = dav
        .request_with("DELETE", &stored.url, &headers, None)
        .await?;
    // Already gone is fine.
    if status != reqwest::StatusCode::NOT_FOUND {
        check(status)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name("abc123@google.com"), "abc123-google.com.ics");
        assert_eq!(file_name("a/b?c#d"), "a-b-c-d.ics");
    }

    #[test]
    fn the_query_escapes_the_uid() {
        assert!(query_body("<x&y>").contains(">&lt;x&amp;y&gt;</c:text-match>"));
    }
}
