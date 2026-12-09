// SPDX-License-Identifier: GPL-3.0-only

//! The user's calendars over CalDAV (RFC 4791), found from
//! `/.well-known/caldav` (RFC 6764): putting a meeting the user answered
//! into their calendar or taking it out again, and the events of the days
//! ahead for the agenda (recurring ones expanded by the server).

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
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
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/">
  <d:prop><d:resourcetype/><c:supported-calendar-component-set/><d:displayname/><a:calendar-color/></d:prop>
</d:propfind>"#;

/// A calendar of one of the accounts, as the calendar view shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCalendar {
    pub account: AccountId,
    /// Its URL, as in [`AgendaItem::calendar`].
    pub id: String,
    pub name: String,
    pub color: Option<[u8; 3]>,
}

/// One of the user's calendars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarInfo {
    pub url: Url,
    /// Its name, or the last part of its path when it has none.
    pub name: String,
    /// Its colour as the server keeps it (`calendar-color`).
    pub color: Option<[u8; 3]>,
}

/// The user's calendars that hold events, from where discovery starts.
pub async fn calendars(dav: &Dav, start: &Url) -> Result<Vec<Url>> {
    Ok(calendar_list(dav, start)
        .await?
        .into_iter()
        .map(|c| c.url)
        .collect())
}

/// `#RRGGBB` or `#RRGGBBAA` (the alpha is left out).
fn parse_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().strip_prefix('#')?;
    if !matches!(hex.len(), 6 | 8) || !hex.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// The user's calendars that hold events, with their names and colours.
pub async fn calendar_list(dav: &Dav, start: &Url) -> Result<Vec<CalendarInfo>> {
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
        .map(|r| {
            let url = dav::resolve(&at, &r.href)?;
            let name = r
                .prop("displayname")
                .map(|n| n.text.trim().to_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| {
                    url.path()
                        .trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                });
            let color = r.prop("calendar-color").and_then(|c| parse_color(&c.text));
            Ok(CalendarInfo { url, name, color })
        })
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
    /// The calendar it is in (its URL).
    pub calendar: String,
    pub uid: String,
    pub summary: String,
    pub location: Option<String>,
    pub description: Option<String>,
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
    crate::calendar::instant(when)
}

fn utc_stamp(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

fn range_body(from: DateTime<Utc>, to: DateTime<Utc>, expand: bool) -> String {
    let (from, to) = (utc_stamp(from), utc_stamp(to));
    let data = if expand {
        format!(r#"<c:calendar-data><c:expand start="{from}" end="{to}"/></c:calendar-data>"#)
    } else {
        "<c:calendar-data/>".to_owned()
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>{data}</d:prop>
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
        let found = match dav
            .multistatus("REPORT", calendar, "1", range_body(from, to, true))
            .await
        {
            Ok((_, found)) => found,
            // A server that refuses to expand: ask for the events as they
            // are; their rules are worked out here.
            Err(Error::Dav(400 | 403 | 415 | 422 | 501)) => {
                dav.multistatus("REPORT", calendar, "1", range_body(from, to, false))
                    .await?
                    .1
            }
            Err(e) => return Err(e),
        };
        for r in &found.responses {
            if let Some(data) = r.prop("calendar-data") {
                items.extend(agenda_items(
                    account,
                    calendar.as_str(),
                    &data.text,
                    from,
                    to,
                ));
            }
        }
    }
    items.sort_by_key(|i| (i.span().0, i.summary.clone()));
    Ok(items)
}

/// The events of one calendar object that fall between `from` and `to`.
fn agenda_items(
    account: AccountId,
    calendar: &str,
    ics: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<AgendaItem> {
    let events = Invite::events(ics);
    // Occurrences replaced by an event of their own (moved, or cancelled).
    let replaced: Vec<(String, DateTime<Utc>)> = events
        .iter()
        .filter_map(|e| Some((e.uid.clone(), moment(e.recurrence_id.as_ref()?))))
        .collect();
    let mut items = Vec::new();
    for e in events {
        let Some(start) = e.start else {
            continue;
        };
        let item = |start: When, end: Option<When>| AgendaItem {
            account,
            calendar: calendar.to_owned(),
            uid: e.uid.clone(),
            summary: e.summary.clone(),
            location: e.location.clone(),
            description: e.description.clone(),
            start,
            end,
        };
        // A server that did not expand a recurring event sends its rule:
        // the occurrences are worked out here.
        let occurrences = if e.recurrence_id.is_none() {
            e.occurrences(from, to)
        } else {
            None
        };
        match occurrences {
            Some(starts) => {
                let length = e.end.map(|end| moment(&end) - moment(&start));
                for at in starts {
                    if replaced.contains(&(e.uid.clone(), moment(&at))) {
                        continue;
                    }
                    let end = length.map(|l| shift(&at, l));
                    if !e.cancelled {
                        items.push(item(at, end));
                    }
                }
            }
            None if !e.cancelled => items.push(item(start, e.end)),
            None => {}
        }
    }
    let mut items: Vec<AgendaItem> = items
        .into_iter()
        .filter(|i| {
            let (start, end) = i.span();
            start < to && (end > from || (start == end && start >= from))
        })
        .collect();
    items.sort_by_key(|i| (i.span().0, i.summary.clone()));
    items
}

/// `when` moved on by `length`, keeping its kind.
fn shift(when: &When, length: Duration) -> When {
    match when {
        When::At(t) => When::At(*t + length),
        When::Unzoned(t) => When::Unzoned(*t + length),
        // Whole days: by whole days.
        When::Day(d) => When::Day(*d + Duration::days(length.num_days().max(1))),
    }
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
    use chrono::TimeZone;

    #[tokio::test]
    async fn calendars_come_with_their_names_and_colours() {
        let home = crate::dav::serve("/cal/", |_, body| {
            let answer = if body.contains("calendar-home-set") {
                r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
<d:response><d:href>/cal/</d:href><d:propstat><d:prop><c:calendar-home-set><d:href>/cal/</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#
            } else {
                r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/">
<d:response><d:href>/cal/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
<d:response><d:href>/cal/work/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Work</d:displayname><a:calendar-color>#3D7ED9FF</a:calendar-color></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
<d:response><d:href>/cal/home/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#
            };
            (207, answer.to_owned())
        })
        .await;
        let dav = Dav::new("me", &crate::backend::Credential::Password("pw".into())).unwrap();
        let list = calendar_list(&dav, &home).await.unwrap();
        let names: Vec<(&str, Option<[u8; 3]>)> =
            list.iter().map(|c| (c.name.as_str(), c.color)).collect();
        assert_eq!(names, [("Work", Some([0x3d, 0x7e, 0xd9])), ("home", None)]);
        assert_eq!(parse_color("#3d7ed9"), Some([0x3d, 0x7e, 0xd9]));
        assert_eq!(parse_color("blue"), None);
    }

    #[tokio::test]
    async fn a_calendar_that_will_not_expand_is_asked_again() {
        let calendar = crate::dav::serve("/cal/", |_, body| {
            if body.contains("expand") {
                return (403, String::new());
            }
            let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:w\r\nSUMMARY:Weekly\r\n\
                DTSTART:20261201T090000Z\r\nDTEND:20261201T100000Z\r\n\
                RRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
            (
                207,
                format!(
                    r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/cal/w.ics</d:href><d:propstat><d:prop><c:calendar-data>{ics}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
                ),
            )
        })
        .await;
        let dav = Dav::new("me", &crate::backend::Credential::Token("t".into())).unwrap();
        let from = Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap();
        let to = Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap();
        let items = events_between(&dav, 1, &[calendar], from, to)
            .await
            .unwrap();
        let starts: Vec<_> = items.iter().map(|i| i.span().0).collect();
        assert_eq!(
            starts,
            [
                Utc.with_ymd_and_hms(2026, 12, 8, 9, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 12, 15, 9, 0, 0).unwrap(),
            ]
        );
    }

    #[test]
    fn rules_the_server_did_not_expand() {
        let at = |m, d, h, min| Utc.with_ymd_and_hms(2026, m, d, h, min, 0).unwrap();
        // Daily at 09:00 UTC from 1 December; the 8th moved to 15:00, the
        // 9th cancelled, the 10th left out (EXDATE).
        let ics = "BEGIN:VCALENDAR\r\n\
            BEGIN:VEVENT\r\nUID:s\r\nSUMMARY:Standup\r\nDTSTART:20261201T090000Z\r\n\
            DURATION:PT15M\r\nRRULE:FREQ=DAILY\r\nEXDATE:20261210T090000Z\r\nEND:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:s\r\nSUMMARY:Standup (moved)\r\nRECURRENCE-ID:20261208T090000Z\r\n\
            DTSTART:20261208T150000Z\r\nDTEND:20261208T151500Z\r\nEND:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:s\r\nSUMMARY:Standup\r\nRECURRENCE-ID:20261209T090000Z\r\n\
            DTSTART:20261209T090000Z\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\n\
            END:VCALENDAR\r\n";
        let items = agenda_items(1, "/cal/", ics, at(12, 7, 0, 0), at(12, 12, 0, 0));
        let got: Vec<_> = items
            .iter()
            .map(|i| (i.summary.as_str(), i.span().0, i.span().1))
            .collect();
        assert_eq!(
            got,
            [
                ("Standup", at(12, 7, 9, 0), at(12, 7, 9, 15)),
                ("Standup (moved)", at(12, 8, 15, 0), at(12, 8, 15, 15)),
                ("Standup", at(12, 11, 9, 0), at(12, 11, 9, 15)),
            ]
        );
    }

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
        let items = agenda_items(1, "/cal/", ics, at(7, 0), at(14, 0));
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
