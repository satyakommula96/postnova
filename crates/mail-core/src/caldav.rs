// SPDX-License-Identifier: GPL-3.0-only

//! The user's calendars over CalDAV (RFC 4791), found from
//! `/.well-known/caldav` (RFC 6764): putting a meeting the user answered
//! into their calendar or taking it out again, and the events of the days
//! ahead for the agenda (recurring ones expanded by the server).

use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};
use url::Url;

use crate::calendar::{Invite, When};
use crate::dav::{self, Dav};
use crate::error::{Error, Result};
use crate::models::AccountId;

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

/// Where an event is kept, its version, and its iCalendar text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub url: Url,
    pub etag: Option<String>,
    pub data: String,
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
            let Some(data) = r.prop("calendar-data") else {
                continue;
            };
            // `text-match` finds the UID within longer ones too.
            let same = Invite::parse(&data.text).is_some_and(|e| e.uid == uid);
            if same && r.status.is_none_or(|s| s < 300) {
                return Ok(Some(Stored {
                    url: dav::resolve(calendar, &r.href)?,
                    etag: r.prop("getetag").map(|e| e.text.trim().to_owned()),
                    data: data.text.clone(),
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
    delete(dav, &stored).await?;
    Ok(true)
}

/// Deletes a stored event, unless it changed since it was read.
pub async fn delete(dav: &Dav, stored: &Stored) -> Result<()> {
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
    Ok(())
}

/// One event (or one occurrence of a recurring one) in the agenda.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgendaItem {
    pub account: AccountId,
    pub uid: String,
    pub summary: String,
    pub location: Option<String>,
    pub start: When,
    pub end: Option<When>,
}

impl AgendaItem {
    /// Whole days rather than times.
    pub fn all_day(&self) -> bool {
        matches!(self.start, When::Day(_))
    }

    /// When it starts and ends as moments: whole days and times without a
    /// zone in the computer's time zone, an end after the start.
    pub fn span(&self) -> (DateTime<Utc>, DateTime<Utc>) {
        let start = moment(&self.start);
        let end = match (&self.end, &self.start) {
            (Some(end), _) => moment(end),
            // A whole day without an end lasts the day (RFC 5545 3.6.1).
            (None, When::Day(_)) => start + Duration::days(1),
            (None, _) => start,
        };
        (start, end.max(start))
    }
}

fn moment(when: &When) -> DateTime<Utc> {
    let local = |naive: chrono::NaiveDateTime| {
        Local
            .from_local_datetime(&naive)
            .earliest()
            .map_or_else(|| naive.and_utc(), |t| t.with_timezone(&Utc))
    };
    match when {
        When::At(t) => *t,
        When::Unzoned(naive) => local(*naive),
        When::Day(day) => local(day.and_hms_opt(0, 0, 0).unwrap_or_default()),
    }
}

fn utc_stamp(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

fn range_body(from: DateTime<Utc>, to: DateTime<Utc>) -> String {
    let (from, to) = (utc_stamp(from), utc_stamp(to));
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop><c:calendar-data><c:expand start="{from}" end="{to}"/></c:calendar-data></d:prop>
  <c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT">
    <c:time-range start="{from}" end="{to}"/>
  </c:comp-filter></c:comp-filter></c:filter>
</c:calendar-query>"#
    )
}

/// The events between `from` and `to` in `calendars`, earliest first.
/// Recurring events come expanded into their occurrences (RFC 4791 9.6.5);
/// cancelled ones are left out.
pub async fn events_between(
    dav: &Dav,
    account: AccountId,
    calendars: &[Url],
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<AgendaItem>> {
    let mut items = Vec::new();
    for calendar in calendars {
        let (_, found) = dav
            .multistatus("REPORT", calendar, "1", range_body(from, to))
            .await?;
        for r in &found.responses {
            if let Some(data) = r.prop("calendar-data") {
                items.extend(agenda_items(account, &data.text, from, to));
            }
        }
    }
    items.sort_by_key(|i| (i.span().0, i.summary.clone()));
    Ok(items)
}

/// The events of one calendar object that fall between `from` and `to`.
fn agenda_items(
    account: AccountId,
    ics: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<AgendaItem> {
    Invite::events(ics)
        .into_iter()
        .filter(|e| !e.cancelled)
        .filter_map(|e| {
            Some(AgendaItem {
                account,
                uid: e.uid,
                summary: e.summary,
                location: e.location,
                start: e.start?,
                end: e.end,
            })
        })
        // A server that did not expand gives the first occurrence of a
        // recurring event, which may be outside the days asked for.
        .filter(|i| {
            let (start, end) = i.span();
            start < to && (end > from || (start == end && start >= from))
        })
        .collect()
}

/// The days an agenda item is on, within `days` (whole-day events can
/// last several).
pub fn days_of(item: &AgendaItem, days: &[NaiveDate]) -> Vec<NaiveDate> {
    let (start, end) = item.span();
    let (start, end) = (start.with_timezone(&Local), end.with_timezone(&Local));
    days.iter()
        .copied()
        .filter(|day| {
            let first = start.date_naive();
            if item.all_day() || end.date_naive() > first {
                // Up to the day the end falls in (an end at midnight
                // belongs to the day before).
                let last = (end - Duration::seconds(1)).date_naive().max(first);
                (first..=last).contains(day)
            } else {
                first == *day
            }
        })
        .collect()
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
    fn agenda_items_within_the_days_asked() {
        let at = |d, h| Utc.with_ymd_and_hms(2026, 12, d, h, 0, 0).unwrap();
        let ics = "BEGIN:VCALENDAR\r\n\
            BEGIN:VEVENT\r\nUID:a\r\nSUMMARY:In\r\nDTSTART:20261207T090000Z\r\nDTEND:20261207T100000Z\r\nEND:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:b\r\nSUMMARY:Before\r\nDTSTART:20261101T090000Z\r\nDTEND:20261101T100000Z\r\nEND:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:c\r\nSUMMARY:Off\r\nSTATUS:CANCELLED\r\nDTSTART:20261207T110000Z\r\nEND:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:d\r\nSUMMARY:Holiday\r\nDTSTART;VALUE=DATE:20261208\r\nDTEND;VALUE=DATE:20261210\r\nEND:VEVENT\r\n\
            END:VCALENDAR\r\n";
        let items = agenda_items(1, ics, at(7, 0), at(14, 0));
        let names: Vec<_> = items.iter().map(|i| i.summary.as_str()).collect();
        assert_eq!(names, ["In", "Holiday"]);
        assert!(items[1].all_day());
        let days: Vec<NaiveDate> = (7..14)
            .map(|d| NaiveDate::from_ymd_opt(2026, 12, d).unwrap())
            .collect();
        // Two whole days: the 8th and the 9th.
        assert_eq!(days_of(&items[1], &days), [days[1], days[2]]);
    }

    #[test]
    fn the_query_escapes_the_uid() {
        assert!(query_body("<x&y>").contains(">&lt;x&amp;y&gt;</c:text-match>"));
    }
}
