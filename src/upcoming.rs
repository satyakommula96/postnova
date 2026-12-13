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
/// so the applet never reads half a file.
pub fn save<'a>(items: impl IntoIterator<Item = &'a AgendaItem>) {
    let mut events: Vec<Event> = items.into_iter().map(event).collect();
    events.sort_by_key(|e| (e.start, e.end));
    let upcoming = Upcoming {
        saved: chrono::Utc::now().timestamp(),
        events,
    };
    let path = path();
    let tmp = path.with_extension("json.part");
    let result = serde_json::to_vec(&upcoming)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&tmp, bytes))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = result {
        tracing::info!("could not save the coming events for the applet: {e}");
    }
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
