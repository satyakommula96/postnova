// SPDX-License-Identifier: GPL-3.0-only

//! Meeting reminders: a notification before each meeting, at the times
//! its own reminders give (or ten minutes before, when it has none), with
//! Join for video meetings and Snooze. The next two days' events are read
//! every few minutes and checked every half minute, also while the app
//! runs without a window. Each read is also saved for the panel applet,
//! which lists the coming events (see `crate::upcoming`).

use std::collections::HashSet;
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};
use cosmic::app::Task;
use mail_core::caldav::AgendaItem;
use mail_core::calendar::PartStat;

use super::{App, Message, Section};

/// How often the events are read again.
const REFRESH: StdDuration = StdDuration::from_secs(5 * 60);
/// Minutes before a meeting without reminders of its own.
const DEFAULT_LEAD: i64 = 10;
/// How long after its start a meeting is still worth a reminder (one
/// that began while the computer slept, say).
const LATE: i64 = 5;
/// Reminders further ahead than this (a day's notice) are not given.
const MAX_LEAD: i64 = 24 * 60;
pub const SNOOZE_MINUTES: i64 = 5;

/// One reminder of one occurrence: its calendar, UID, start and lead.
type Key = (String, String, i64, i64);

#[derive(Debug, Default)]
pub struct State {
    upcoming: Vec<AgendaItem>,
    fetched: Option<Instant>,
    fetching: bool,
    /// Reminders already given.
    given: HashSet<Key>,
    /// Snoozed meetings, and when to remind of them again.
    snoozed: Vec<(DateTime<Utc>, AgendaItem)>,
}

#[derive(Debug, Clone)]
pub enum RemindMsg {
    Tick,
    Loaded(Result<Vec<AgendaItem>, String>),
    Snooze(Box<AgendaItem>),
    /// Shows the meeting in the calendar.
    Show(Box<AgendaItem>),
}

impl App {
    pub(super) fn on_reminder(&mut self, msg: RemindMsg) -> Task<Message> {
        match msg {
            RemindMsg::Tick => {
                let mut tasks = vec![self.fetch_upcoming(false)];
                tasks.extend(self.due_reminders(Utc::now()));
                Task::batch(tasks)
            }
            RemindMsg::Loaded(result) => {
                self.reminders.fetching = false;
                match result {
                    Ok(items) => {
                        self.reminders.fetched = Some(Instant::now());
                        let hidden = &self.settings.hidden_calendars;
                        crate::upcoming::save(items.iter().filter(|item| {
                            !hidden.contains(&item.calendar) && !self.declined(item)
                        }));
                        self.reminders.upcoming = items;
                        Task::batch(self.due_reminders(Utc::now()))
                    }
                    Err(e) => {
                        // Tried again at the next refresh.
                        self.reminders.fetched = Some(Instant::now());
                        tracing::info!("no meetings to remind of: {e}");
                        Task::none()
                    }
                }
            }
            RemindMsg::Snooze(item) => {
                let at = Utc::now() + Duration::minutes(SNOOZE_MINUTES);
                self.reminders.snoozed.push((at, *item));
                Task::none()
            }
            RemindMsg::Show(item) => {
                let day = item.span().0.with_timezone(&chrono::Local).date_naive();
                Task::batch([
                    self.open_calendar_day(day),
                    self.on_calendar(super::CalMsg::Open(item)),
                ])
            }
        }
    }

    /// Shows the window on the calendar, at `day`.
    pub(super) fn open_calendar_day(&mut self, day: chrono::NaiveDate) -> Task<Message> {
        let focus = match self.core.main_window_id() {
            Some(id) => cosmic::iced::window::gain_focus(id),
            None => self.show_window(),
        };
        Task::batch([
            focus,
            self.show_section(Section::Calendar),
            self.on_calendar(super::CalMsg::Pick(day)),
        ])
    }

    /// Reads the coming events again, when due (or `now`). Also with
    /// reminders turned off: the panel applet lists them.
    pub(super) fn fetch_upcoming(&mut self, now: bool) -> Task<Message> {
        if self.reminders.fetching {
            return Task::none();
        }
        let stale = self
            .reminders
            .fetched
            .is_none_or(|t| t.elapsed() >= REFRESH);
        if !(now || stale) {
            return Task::none();
        }
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        self.reminders.fetching = true;
        cosmic::task::future(async move {
            let from = Utc::now() - Duration::hours(1);
            let to = Utc::now() + Duration::days(2);
            let result = service
                .calendar_range(from, to)
                .await
                .map(|(_, items)| items)
                .map_err(|e| e.to_string());
            Message::Reminders(RemindMsg::Loaded(result))
        })
    }

    /// The notifications due at `now`: one per meeting, however many of
    /// its reminders have come round.
    fn due_reminders(&mut self, now: DateTime<Utc>) -> Vec<Task<Message>> {
        if !self.settings.meeting_reminders {
            return Vec::new();
        }
        let mut due: Vec<AgendaItem> = Vec::new();
        let hidden = &self.settings.hidden_calendars;
        for item in &self.reminders.upcoming {
            if item.all_day() || hidden.contains(&item.calendar) || self.declined(item) {
                continue;
            }
            let fire = is_due(item, now, &mut self.reminders.given);
            if fire {
                due.push(item.clone());
            }
        }
        let (now_due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.reminders.snoozed)
            .into_iter()
            .partition(|(at, _)| *at <= now);
        self.reminders.snoozed = later;
        due.extend(now_due.into_iter().map(|(_, item)| item));
        // One sound, however many meetings are due at once.
        if !due.is_empty() {
            crate::sound::play_reminder(&self.settings.reminder_sound);
        }
        due.into_iter()
            .inspect(|item| tracing::info!(uid = %item.uid, "meeting reminder"))
            .map(|item| crate::notifications::meeting(item, now))
            .collect()
    }

    /// Whether the account's owner said no to the meeting.
    fn declined(&self, item: &AgendaItem) -> bool {
        let Some(account) = self.accounts.iter().find(|a| a.id == item.account) else {
            return false;
        };
        item.attendees.iter().any(|a| {
            a.address.email.eq_ignore_ascii_case(&account.config.email)
                && a.status == PartStat::Declined
        })
    }
}

/// Whether a reminder of `item` has come round by `now` and was not
/// given yet; marks the ones that have as given.
fn is_due(item: &AgendaItem, now: DateTime<Utc>, given: &mut HashSet<Key>) -> bool {
    let start = item.span().0;
    if now >= start + Duration::minutes(LATE) {
        return false;
    }
    let leads: Vec<i64> = if item.alarms.is_empty() {
        vec![DEFAULT_LEAD]
    } else {
        item.alarms
            .iter()
            .copied()
            .filter(|l| (0..=MAX_LEAD).contains(l))
            .collect()
    };
    let mut fire = false;
    for lead in leads {
        let key: Key = (
            item.calendar.clone(),
            item.uid.clone(),
            start.timestamp(),
            lead,
        );
        if now >= start - Duration::minutes(lead) && given.insert(key) {
            fire = true;
        }
    }
    fire
}

#[cfg(test)]
mod tests {
    use mail_core::calendar::When;

    use super::*;

    fn meeting(start: DateTime<Utc>, alarms: Vec<i64>) -> AgendaItem {
        AgendaItem {
            account: 1,
            calendar: "/cal/".into(),
            uid: "m".into(),
            summary: "Standup".into(),
            location: None,
            description: None,
            start: When::At(start),
            end: Some(When::At(start + Duration::minutes(30))),
            recurrence: None,
            rrule: None,
            alarms,
            meeting: None,
            organizer: None,
            attendees: Vec::new(),
        }
    }

    #[test]
    fn each_reminder_once_and_none_for_meetings_long_begun() {
        let start = Utc::now();
        let minutes = |m| start + Duration::minutes(m);
        let mut given = HashSet::new();
        // Without reminders of its own: ten minutes before, once.
        let plain = meeting(start, Vec::new());
        assert!(!is_due(&plain, minutes(-11), &mut given));
        assert!(is_due(&plain, minutes(-10), &mut given));
        assert!(!is_due(&plain, minutes(-9), &mut given));
        // Its own: a day and fifteen minutes before. Opened late, the
        // missed ones come as one.
        let mut own = meeting(start, vec![1440, 15]);
        own.uid = "own".into();
        assert!(is_due(&own, minutes(-14), &mut given));
        assert!(!is_due(&own, minutes(-1), &mut given));
        // Five minutes into a meeting, no more reminders.
        let mut late = meeting(start, Vec::new());
        late.uid = "late".into();
        assert!(is_due(&late, minutes(4), &mut HashSet::new()));
        assert!(!is_due(&late, minutes(5), &mut HashSet::new()));
    }
}
