// SPDX-License-Identifier: GPL-3.0-only

//! The calendars in a Google account's calendar list. Google's CalDAV
//! lists only the account's own calendar; the others the user sees in
//! Google Calendar (colleagues', shared and subscribed ones, holidays)
//! each have a CalDAV address of their own, found through the Calendar
//! API. Needs the Calendar API turned on in the project; the `calendar`
//! scope already covers it.

use crate::caldav::CalendarInfo;
use crate::error::{Error, Result};

const LIST: &str = "https://www.googleapis.com/calendar/v3/users/me/calendarList";
const CALDAV: &str = "https://apidata.googleusercontent.com/caldav/v2/";
/// Pages read at most.
const MAX_PAGES: usize = 4;

/// The calendars shown in the user's Google Calendar, their own first.
pub async fn calendars(token: &str) -> Result<Vec<CalendarInfo>> {
    let http = crate::http::client().ok_or_else(|| Error::Tls("could not set up HTTPS".into()))?;
    let mut found = Vec::new();
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut params = vec![("maxResults", "250")];
        if let Some(t) = &page_token {
            params.push(("pageToken", t));
        }
        let url = url::Url::parse_with_params(LIST, &params)
            .map_err(|e| Error::Web(format!("calendar list: {e}")))?;
        let response = http
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| Error::Web(format!("calendar list: {e}")))?;
        let status = response.status();
        let body = response
            .bytes()
            .await
            .map_err(|e| Error::Web(format!("calendar list: {e}")))?;
        if !status.is_success() {
            // 403: the Calendar API is not turned on in the project.
            return Err(Error::Web(format!("the calendar list answered {status}")));
        }
        let (calendars, next) = parse_page(&body)?;
        found.extend(calendars);
        match next {
            Some(next) => page_token = Some(next),
            None => break,
        }
    }
    found.sort_by_key(|(primary, _)| !primary);
    Ok(found.into_iter().map(|(_, c)| c).collect())
}

/// A listed calendar, and whether it is the account's own.
type Listed = (bool, CalendarInfo);

/// A calendar's CalDAV address.
fn caldav_url(id: &str) -> Option<url::Url> {
    let mut url = url::Url::parse(CALDAV).ok()?;
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .push(id)
        .push("events")
        .push("");
    Some(url)
}

/// One page of the calendar list: its shown calendars (whether each is
/// the account's own), and the next page's token.
fn parse_page(body: &[u8]) -> Result<(Vec<Listed>, Option<String>)> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Page {
        #[serde(default)]
        items: Vec<Entry>,
        next_page_token: Option<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        id: String,
        summary: Option<String>,
        summary_override: Option<String>,
        background_color: Option<String>,
        #[serde(default)]
        selected: bool,
        #[serde(default)]
        hidden: bool,
        #[serde(default)]
        primary: bool,
        /// owner, writer, reader or freeBusyReader.
        #[serde(default)]
        access_role: String,
    }
    let page: Page = serde_json::from_slice(body)
        .map_err(|e| Error::Web(format!("unexpected calendar list: {e}")))?;
    let calendars = page
        .items
        .into_iter()
        // As in Google Calendar: the ticked ones.
        .filter(|e| e.selected && !e.hidden)
        .filter_map(|e| {
            let url = caldav_url(&e.id)?;
            let name = e
                .summary_override
                .or(e.summary)
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| e.id.clone());
            let color = e
                .background_color
                .as_deref()
                .and_then(crate::caldav::parse_color);
            let writable = matches!(e.access_role.as_str(), "owner" | "writer");
            Some((
                e.primary,
                CalendarInfo {
                    url,
                    name,
                    color,
                    writable,
                },
            ))
        })
        .collect();
    Ok((calendars, page.next_page_token.filter(|t| !t.is_empty())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ticked_calendars_with_their_caldav_addresses() {
        let body = br##"{
          "items": [
            {"id": "team@group.calendar.google.com", "summary": "Vacation calendar",
             "backgroundColor": "#16a765", "selected": true},
            {"id": "me@example.org", "summary": "me@example.org", "summaryOverride": "Me",
             "backgroundColor": "#9fe1e7", "selected": true, "primary": true},
            {"id": "en.indian#holiday@group.v.calendar.google.com", "summary": "Holidays",
             "selected": true},
            {"id": "addressbook#contacts@group.v.calendar.google.com", "summary": "Birthdays"},
            {"id": "gone@group.calendar.google.com", "selected": true, "hidden": true}
          ]
        }"##;
        let (found, next) = parse_page(body).unwrap();
        assert_eq!(next, None);
        let got: Vec<(bool, &str, &str, Option<[u8; 3]>)> = found
            .iter()
            .map(|(p, c)| (*p, c.name.as_str(), c.url.as_str(), c.color))
            .collect();
        assert_eq!(
            got,
            [
                (
                    false,
                    "Vacation calendar",
                    "https://apidata.googleusercontent.com/caldav/v2/team@group.calendar.google.com/events/",
                    Some([0x16, 0xa7, 0x65])
                ),
                (
                    true,
                    "Me",
                    "https://apidata.googleusercontent.com/caldav/v2/me@example.org/events/",
                    Some([0x9f, 0xe1, 0xe7])
                ),
                (
                    false,
                    "Holidays",
                    "https://apidata.googleusercontent.com/caldav/v2/en.indian%23holiday@group.v.calendar.google.com/events/",
                    None
                ),
            ]
        );
    }
}
