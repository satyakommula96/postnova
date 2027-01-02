// SPDX-License-Identifier: GPL-3.0-only

//! The coming events, saved for the panel applet: it runs apart from the
//! app and reads them from `upcoming.json` beside the mail database, as it
//! reads the database for unread mail. Saved each time the app reads the
//! next two days' events for its reminders (every few minutes).

use std::path::PathBuf;

use chrono::{Local, NaiveDate};
use mail_core::caldav::AgendaItem;
use serde::Serialize;

/// One event, as the applet shows it.
#[derive(Debug, Serialize, PartialEq)]
struct Event {
    title: String,
    /// Unix seconds.
    start: i64,
    end: i64,
    all_day: bool,
    /// The day it starts on, here (for "open the calendar on that day").
    day: NaiveDate,
}

#[derive(Debug, Serialize)]
struct Upcoming {
    /// When the app saved this (unix seconds).
    saved: i64,
    events: Vec<Event>,
}

fn path() -> PathBuf {
    mail_core::service::default_db_path().with_file_name("upcoming.json")
}

/// Saves `items`, soonest first. Written to a temporary file and renamed,
/// so the applet never reads half a file. In the background: the window
/// would wait for the disk.
pub fn save<'a>(items: impl IntoIterator<Item = &'a AgendaItem>) {
    let upcoming = upcoming(items);
    std::thread::spawn(move || {
        if let Err(e) = save_to(&path(), &upcoming) {
            tracing::info!("could not save the coming events for the applet: {e}");
        }
    });
}

fn upcoming<'a>(items: impl IntoIterator<Item = &'a AgendaItem>) -> Upcoming {
    let mut events: Vec<Event> = items.into_iter().map(event).collect();
    events.sort_by_key(|e| (e.start, e.end));
    Upcoming {
        saved: chrono::Utc::now().timestamp(),
        events,
    }
}

fn save_to(path: &std::path::Path, upcoming: &Upcoming) -> std::io::Result<()> {
    let tmp = path.with_extension("json.part");
    std::fs::write(&tmp, serde_json::to_vec(upcoming)?)?;
    std::fs::rename(&tmp, path)
}

fn event(item: &AgendaItem) -> Event {
    let (start, end) = item.span();
    Event {
        title: item.summary.clone(),
        start: start.timestamp(),
        end: end.timestamp(),
        all_day: item.all_day(),
        day: start.with_timezone(&Local).date_naive(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use mail_core::calendar::When;

    fn item(summary: &str, start: When, end: Option<When>) -> AgendaItem {
        AgendaItem {
            account: 1,
            calendar: "https://example.org/cal/".into(),
            uid: summary.into(),
            summary: summary.into(),
            location: None,
            description: None,
            start,
            end,
            recurrence: None,
            rrule: None,
            alarms: Vec::new(),
            meeting: None,
            organizer: None,
            attendees: Vec::new(),
        }
    }

    #[test]
    fn events_are_saved_soonest_first_for_the_applet() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upcoming.json");
        let at = |h| When::At(Utc.with_ymd_and_hms(2026, 12, 14, h, 0, 0).unwrap());
        let day = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let items = [
            item("Standup", at(9), Some(at(10))),
            item("Holiday", When::Day(day), None),
            item("Early", at(7), Some(at(8))),
        ];
        save_to(&path, &upcoming(&items)).unwrap();
        assert!(!path.with_extension("json.part").exists());
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let events = saved["events"].as_array().unwrap();
        let titles: Vec<&str> = events
            .iter()
            .map(|e| e["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["Early", "Standup", "Holiday"]);
        // The fields the applet reads.
        assert_eq!(
            events[0]["start"],
            Utc.with_ymd_and_hms(2026, 12, 14, 7, 0, 0)
                .unwrap()
                .timestamp()
        );
        assert_eq!(events[2]["all_day"], true);
        assert!(saved["saved"].as_i64().unwrap() > 0);
    }
}
