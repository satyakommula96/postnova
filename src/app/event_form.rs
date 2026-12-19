// SPDX-License-Identifier: GPL-3.0-only

//! Adding and changing events: the form in the side panel, and deleting.
//! A change to a recurring event is for that occurrence or for all of
//! them, as the user picks when saving or deleting.

use chrono::{Duration, Local, NaiveDate, NaiveTime, TimeZone, Timelike, Utc};
use cosmic::app::Task;
use cosmic::iced::widget::text_editor;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::caldav::AgendaItem;
use mail_core::calendar::When;
use mail_core::calendar::edit::{Draft, Repeat, Scope};
use mail_core::models::{AccountId, Address};
use mail_core::service::{EventChange, InviteWording};

use super::{App, CalMsg, Drawer, Message};
use crate::fl;

/// The reminders offered, in minutes before the start.
const ALARMS: [Option<i64>; 8] = [
    None,
    Some(0),
    Some(5),
    Some(10),
    Some(15),
    Some(30),
    Some(60),
    Some(1440),
];

pub struct EventForm {
    /// The event changed; `None` for a new one.
    original: Option<AgendaItem>,
    account: AccountId,
    /// The calendars it can go in (new events only): account, URL.
    calendars: Vec<(AccountId, String)>,
    calendar_labels: Vec<String>,
    calendar: usize,
    title: String,
    location: String,
    notes: text_editor::Content,
    all_day: bool,
    start_date: String,
    start_time: String,
    end_date: String,
    end_time: String,
    alarm_labels: Vec<String>,
    alarm: usize,
    alarm_changed: bool,
    repeat_labels: Vec<String>,
    repeat: usize,
    repeat_changed: bool,
    /// A rule the form cannot show, kept unless changed.
    custom_rule: bool,
    /// The people invited (not the organizer).
    guests: Vec<Address>,
    guests_changed: bool,
    guest_input: String,
    /// The date being picked in the small month, and the month shown.
    picking: Option<(Which, NaiveDate)>,
    saving: bool,
    error: Option<String>,
}

/// The start or the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Start,
    End,
}

impl std::fmt::Debug for EventForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventForm")
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub enum FormMsg {
    Title(String),
    Location(String),
    Notes(text_editor::Action),
    AllDay(bool),
    StartDate(String),
    StartTime(String),
    EndDate(String),
    EndTime(String),
    Calendar(usize),
    Alarm(usize),
    Repeat(usize),
    GuestInput(String),
    AddGuest,
    RemoveGuest(usize),
    /// Opens (or closes) the small month for a date.
    Pick(Which),
    PickMonth(NaiveDate),
    PickDay(NaiveDate),
}

fn alarm_label(alarm: Option<i64>) -> String {
    match alarm {
        None => fl!("reminder-none"),
        Some(0) => fl!("reminder-at-start"),
        Some(m) if m % 1440 == 0 => {
            let days = m / 1440;
            fl!("reminder-days", days = days)
        }
        Some(m) if m % 60 == 0 => {
            let hours = m / 60;
            fl!("reminder-hours", hours = hours)
        }
        Some(m) => fl!("reminder-minutes", minutes = m),
    }
}

fn repeat_label(repeat: Option<Repeat>) -> String {
    match repeat {
        None => fl!("repeat-none"),
        Some(Repeat::Daily) => fl!("repeat-daily"),
        Some(Repeat::Weekly) => fl!("repeat-weekly"),
        Some(Repeat::Monthly) => fl!("repeat-monthly"),
        Some(Repeat::Yearly) => fl!("repeat-yearly"),
    }
}

fn date_text(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

fn parse_date(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok()
}

/// `9`, `9:30`, `09:30` and `0930` all read.
fn parse_time(text: &str) -> Option<NaiveTime> {
    let text = text.trim();
    NaiveTime::parse_from_str(text, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(text, "%H%M"))
        .ok()
        .or_else(|| NaiveTime::from_hms_opt(text.parse().ok()?, 0, 0))
}

impl EventForm {
    /// Changing an event rather than adding one.
    pub fn editing(&self) -> bool {
        self.original.is_some()
    }

    fn new(
        original: Option<AgendaItem>,
        account: AccountId,
        calendars: Vec<(AccountId, String)>,
        calendar_labels: Vec<String>,
        start: When,
        end: When,
    ) -> Self {
        let local = |w: &When| match w {
            When::At(t) => t.with_timezone(&Local).naive_local(),
            When::Unzoned(t) => *t,
            When::Day(d) => d.and_hms_opt(9, 0, 0).unwrap_or_default(),
        };
        let all_day = matches!(start, When::Day(_));
        let (start_local, mut end_local) = (local(&start), local(&end));
        if all_day {
            // Shown as the last day, not the day after.
            end_local -= Duration::days(1);
            end_local = end_local.max(start_local);
        }
        let (alarm, rule) = match &original {
            Some(item) => (
                ALARMS
                    .iter()
                    .position(|a| *a == item.alarms.first().copied())
                    .unwrap_or(0),
                item.rrule.clone(),
            ),
            None => (3, None),
        };
        let custom_rule = rule.as_deref().is_some_and(|r| Repeat::of(r).is_none());
        let repeat = rule
            .as_deref()
            .and_then(Repeat::of)
            .and_then(|r| Repeat::ALL.iter().position(|x| *x == r))
            .map_or(0, |i| i + 1);
        let mut repeat_labels: Vec<String> = std::iter::once(repeat_label(None))
            .chain(Repeat::ALL.iter().map(|r| repeat_label(Some(*r))))
            .collect();
        if custom_rule {
            repeat_labels.push(fl!("repeat-custom"));
        }
        let repeat = if custom_rule {
            repeat_labels.len() - 1
        } else {
            repeat
        };
        let item = original.as_ref();
        // The guests: everyone invited but the organizer.
        let guests = item
            .map(|i| {
                let organizer = i.organizer.as_ref().map(|o| o.email.to_lowercase());
                i.attendees
                    .iter()
                    .map(|a| a.address.clone())
                    .filter(|a| Some(a.email.to_lowercase()) != organizer)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            guests,
            guests_changed: false,
            guest_input: String::new(),
            picking: None,
            account,
            calendars,
            calendar_labels,
            calendar: 0,
            title: item.map(|i| i.summary.clone()).unwrap_or_default(),
            location: item.and_then(|i| i.location.clone()).unwrap_or_default(),
            notes: text_editor::Content::with_text(
                &item
                    .and_then(|i| i.description.as_deref())
                    .map(mail_core::notes::plain)
                    .unwrap_or_default(),
            ),
            all_day,
            start_date: date_text(start_local.date()),
            start_time: start_local.format("%H:%M").to_string(),
            end_date: date_text(end_local.date()),
            end_time: end_local.format("%H:%M").to_string(),
            alarm_labels: ALARMS.iter().map(|a| alarm_label(*a)).collect(),
            alarm,
            alarm_changed: original.is_none(),
            repeat_labels,
            repeat,
            repeat_changed: original.is_none(),
            custom_rule,
            saving: false,
            error: None,
            original,
        }
    }

    /// The notes to save: as they were, formatting and all, unless the text
    /// was changed here.
    fn description(&self) -> String {
        let text = self.notes.text();
        match self.original.as_ref().and_then(|i| i.description.as_ref()) {
            Some(was) if mail_core::notes::plain(was).trim() == text.trim() => was.clone(),
            _ => text,
        }
    }

    /// What the form says, or why it cannot be saved.
    fn draft(&self) -> Result<Draft, String> {
        let start_day = parse_date(&self.start_date).ok_or_else(|| fl!("event-bad-date"))?;
        let end_day = parse_date(&self.end_date).ok_or_else(|| fl!("event-bad-date"))?;
        let (start, end) = if self.all_day {
            if end_day < start_day {
                return Err(fl!("event-ends-before"));
            }
            mail_core::calendar::edit::days(start_day, end_day)
        } else {
            let start_time = parse_time(&self.start_time).ok_or_else(|| fl!("event-bad-time"))?;
            let end_time = parse_time(&self.end_time).ok_or_else(|| fl!("event-bad-time"))?;
            let at = |day: NaiveDate, time: NaiveTime| {
                Local
                    .from_local_datetime(&day.and_time(time))
                    .earliest()
                    .map(|t| When::At(t.with_timezone(&Utc)))
                    .ok_or_else(|| fl!("event-bad-time"))
            };
            let (start, end) = (at(start_day, start_time)?, at(end_day, end_time)?);
            if mail_core::calendar::instant(&end) < mail_core::calendar::instant(&start) {
                return Err(fl!("event-ends-before"));
            }
            (start, end)
        };
        let repeat = match self.repeat {
            0 => None,
            i => Repeat::ALL.get(i - 1).copied(),
        };
        Ok(Draft {
            summary: if self.title.trim().is_empty() {
                fl!("event-untitled")
            } else {
                self.title.clone()
            },
            location: self.location.clone(),
            description: self.description(),
            start,
            end,
            alarm: self.alarm_changed.then(|| ALARMS[self.alarm]),
            // A custom rule stays unless another repeat was picked.
            repeat: (self.repeat_changed
                && !(self.custom_rule && self.repeat == self.repeat_labels.len() - 1))
                .then_some(repeat),
            guests: self.guests_changed.then(|| self.guests.clone()),
            organizer: None,
        })
    }
}

impl App {
    /// Whether the user can change this event: in a calendar they can
    /// write to, and not someone else's meeting.
    pub(super) fn can_edit(&self, item: &AgendaItem) -> bool {
        let writable = self
            .calendar_info(&item.calendar)
            .is_some_and(|c| c.writable);
        let mine = match &item.organizer {
            None => true,
            Some(organizer) => self
                .accounts
                .iter()
                .find(|a| a.id == item.account)
                .is_some_and(|a| a.config.email.eq_ignore_ascii_case(&organizer.email)),
        };
        writable && mine
    }

    /// Opens the form for a new event, from `start` (a day, and an hour
    /// unless a whole day) or the next hour.
    pub(super) fn new_event(&mut self, day: Option<NaiveDate>, hour: Option<u32>) -> Task<Message> {
        let calendars: Vec<_> = self
            .writable_calendars()
            .into_iter()
            .map(|c| ((c.account, c.id.clone()), self.calendar_label(c)))
            .collect();
        if calendars.is_empty() {
            return Task::none();
        }
        let now = Local::now();
        let day = day.unwrap_or_else(|| self.calendar.anchor.unwrap_or(now.date_naive()));
        let hour = hour.unwrap_or(if day == now.date_naive() {
            (now.hour() + 1).min(23)
        } else {
            9
        });
        let start = Local
            .from_local_datetime(&day.and_hms_opt(hour, 0, 0).unwrap_or_default())
            .earliest()
            .map_or_else(Utc::now, |t| t.with_timezone(&Utc));
        let (ids, labels): (Vec<_>, Vec<_>) = calendars.into_iter().unzip();
        let account = ids[0].0;
        self.calendar.form = Some(EventForm::new(
            None,
            account,
            ids,
            labels,
            When::At(start),
            When::At(start + Duration::hours(1)),
        ));
        self.open_drawer(Drawer::EventEdit)
    }

    pub(super) fn edit_event(&mut self, item: AgendaItem) -> Task<Message> {
        let end = item.end.unwrap_or(item.start);
        let label = self
            .calendar_info(&item.calendar)
            .map(|c| self.calendar_label(c))
            .unwrap_or_default();
        self.calendar.form = Some(EventForm::new(
            Some(item.clone()),
            item.account,
            vec![(item.account, item.calendar.clone())],
            vec![label],
            item.start,
            end,
        ));
        self.open_drawer(Drawer::EventEdit)
    }

    fn open_drawer(&mut self, drawer: Drawer) -> Task<Message> {
        self.form = None;
        self.settings_open = false;
        self.drawer = Some(drawer);
        self.core.set_show_context(true);
        Task::none()
    }

    pub(super) fn on_event_form(&mut self, msg: FormMsg) -> Task<Message> {
        let Some(form) = self.calendar.form.as_mut() else {
            return Task::none();
        };
        form.error = None;
        match msg {
            FormMsg::Title(t) => form.title = t,
            FormMsg::Location(t) => form.location = t,
            FormMsg::Notes(action) => form.notes.perform(action),
            FormMsg::AllDay(on) => form.all_day = on,
            FormMsg::StartDate(t) => {
                // The end keeps its distance from the start.
                if let (Some(old), Some(new), Some(end)) = (
                    parse_date(&form.start_date),
                    parse_date(&t),
                    parse_date(&form.end_date),
                ) {
                    form.end_date = date_text(end + (new - old));
                }
                form.start_date = t;
            }
            FormMsg::StartTime(t) => {
                if let (Some(old), Some(new), Some(end)) = (
                    parse_time(&form.start_time),
                    parse_time(&t),
                    parse_time(&form.end_time),
                ) && form.start_date == form.end_date
                {
                    let moved = end + (new - old);
                    if moved > new {
                        form.end_time = moved.format("%H:%M").to_string();
                    }
                }
                form.start_time = t;
            }
            FormMsg::EndDate(t) => form.end_date = t,
            FormMsg::EndTime(t) => form.end_time = t,
            FormMsg::Calendar(i) => {
                if let Some((account, _)) = form.calendars.get(i) {
                    form.account = *account;
                    form.calendar = i;
                }
            }
            FormMsg::Alarm(i) => {
                form.alarm = i;
                form.alarm_changed = true;
            }
            FormMsg::Repeat(i) => {
                form.repeat = i;
                form.repeat_changed = true;
            }
            FormMsg::GuestInput(t) => {
                // A comma or a space ends an address.
                if t.ends_with([',', ' ', ';']) {
                    form.guest_input = t.trim_end_matches([',', ' ', ';']).to_owned();
                    return self.on_event_form(FormMsg::AddGuest);
                }
                form.guest_input = t;
            }
            FormMsg::AddGuest => {
                for email in form.guest_input.clone().split([',', ';', ' ']) {
                    let email = email.trim().trim_matches(['<', '>']);
                    if email.is_empty() {
                        continue;
                    }
                    if !email.contains('@') || email.starts_with('@') || email.ends_with('@') {
                        form.error = Some(fl!("event-bad-guest", address = email.to_owned()));
                        return Task::none();
                    }
                    if !form
                        .guests
                        .iter()
                        .any(|g| g.email.eq_ignore_ascii_case(email))
                    {
                        form.guests.push(Address {
                            name: None,
                            email: email.to_owned(),
                        });
                        form.guests_changed = true;
                    }
                }
                form.guest_input.clear();
            }
            FormMsg::RemoveGuest(i) => {
                if i < form.guests.len() {
                    form.guests.remove(i);
                    form.guests_changed = true;
                }
            }
            FormMsg::Pick(which) => {
                let current = match which {
                    Which::Start => parse_date(&form.start_date),
                    Which::End => parse_date(&form.end_date),
                };
                form.picking = match form.picking {
                    Some((open, _)) if open == which => None,
                    _ => Some((which, current.unwrap_or_else(|| Local::now().date_naive()))),
                };
            }
            FormMsg::PickMonth(month) => {
                if let Some((_, shown)) = form.picking.as_mut() {
                    *shown = month;
                }
            }
            FormMsg::PickDay(day) => {
                let Some((which, _)) = form.picking.take() else {
                    return Task::none();
                };
                let text = date_text(day);
                return self.on_event_form(match which {
                    Which::Start => FormMsg::StartDate(text),
                    Which::End => FormMsg::EndDate(text),
                });
            }
        }
        Task::none()
    }

    pub(super) fn save_event(&mut self, scope: Scope) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let Some(form) = self.calendar.form.as_mut() else {
            return Task::none();
        };
        let draft = match form.draft() {
            Ok(draft) => draft,
            Err(e) => {
                form.error = Some(e);
                return Task::none();
            }
        };
        form.saving = true;
        let account = form.account;
        let mut draft = draft;
        draft.organizer = self
            .accounts
            .iter()
            .find(|a| a.id == account)
            .map(|a| Address {
                name: Some(a.config.name.clone()).filter(|n| !n.is_empty()),
                email: a.config.email.clone(),
            });
        let change = match &form.original {
            None => EventChange::Create {
                calendar: form.calendars[form.calendar].1.clone(),
                draft,
            },
            Some(item) => EventChange::Edit {
                calendar: item.calendar.clone(),
                uid: item.uid.clone(),
                occurrence: item.recurrence,
                shown: item.start,
                scope,
                draft,
            },
        };
        change_task(service, account, change)
    }

    /// Saves an event dragged to another time (that occurrence alone,
    /// for a recurring one).
    pub(super) fn save_move(&mut self, item: &AgendaItem, to: &AgendaItem) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let draft = Draft {
            summary: item.summary.clone(),
            location: item.location.clone().unwrap_or_default(),
            description: item.description.clone().unwrap_or_default(),
            start: to.start,
            end: to.end.unwrap_or(to.start),
            alarm: None,
            repeat: None,
            guests: None,
            organizer: None,
        };
        let change = EventChange::Edit {
            calendar: item.calendar.clone(),
            uid: item.uid.clone(),
            occurrence: item.recurrence,
            shown: item.start,
            scope: Scope::One,
            draft,
        };
        change_task(service, item.account, change)
    }

    pub(super) fn delete_event(&mut self, scope: Scope) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let Some(item) = self.calendar.selected.clone() else {
            return Task::none();
        };
        self.calendar.deleting = true;
        let change = EventChange::Delete {
            calendar: item.calendar.clone(),
            uid: item.uid.clone(),
            occurrence: item.recurrence,
            scope,
        };
        change_task(service, item.account, change)
    }

    pub(super) fn on_event_saved(&mut self, result: Result<usize, String>) -> Task<Message> {
        self.calendar.deleting = false;
        self.calendar.drag = None;
        match result {
            Ok(emailed) => {
                let told = if emailed > 0 {
                    self.toasts
                        .push(widget::toaster::Toast::new(fl!(
                            "guests-emailed",
                            count = emailed
                        )))
                        .map(cosmic::Action::App)
                } else {
                    Task::none()
                };
                self.calendar.form = None;
                self.calendar.selected = None;
                self.drawer = None;
                self.core.set_show_context(false);
                Task::batch([
                    told,
                    self.on_calendar(CalMsg::Refresh),
                    self.fetch_upcoming(true),
                ])
            }
            Err(e) => {
                let message = if e.contains("412") {
                    fl!("event-changed-meanwhile")
                } else {
                    fl!("event-not-saved", error = e)
                };
                match self.calendar.form.as_mut() {
                    Some(form) if self.drawer == Some(Drawer::EventEdit) => {
                        form.saving = false;
                        form.error = Some(message);
                    }
                    _ => self.calendar.delete_error = Some(message),
                }
                Task::none()
            }
        }
    }

    /// The form in the side panel.
    pub(super) fn event_form_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let Some(form) = &self.calendar.form else {
            return widget::text::body("").into();
        };
        let send = |m: FormMsg| Message::Calendar(CalMsg::Form(m));
        let label = |text: String| widget::text::caption_heading(text);
        let mut column = widget::column::with_capacity(16)
            .spacing(spacing.space_s)
            .push(
                widget::text_input(fl!("event-title"), &form.title)
                    .on_input(move |t| send(FormMsg::Title(t))),
            );
        if form.original.is_none() && form.calendars.len() > 1 {
            column = column.push(
                widget::column::with_capacity(2)
                    .spacing(spacing.space_xxxs)
                    .push(label(fl!("event-calendar")))
                    .push(widget::dropdown(
                        &form.calendar_labels,
                        Some(form.calendar),
                        move |i| send(FormMsg::Calendar(i)),
                    )),
            );
        }
        column = column.push(
            widget::row::with_capacity(2)
                .spacing(spacing.space_s)
                .align_y(Alignment::Center)
                .push(widget::text::body(fl!("event-all-day")))
                .push(widget::space::horizontal())
                .push(widget::toggler(form.all_day).on_toggle(move |on| send(FormMsg::AllDay(on)))),
        );
        let week_start = self.week_start();
        // A date (with the small month to pick it, when open) and a time.
        let when = |which: Which, date: &str, time: &str| {
            let on_date = move |t| match which {
                Which::Start => FormMsg::StartDate(t),
                Which::End => FormMsg::EndDate(t),
            };
            let on_time = move |t| match which {
                Which::Start => FormMsg::StartTime(t),
                Which::End => FormMsg::EndTime(t),
            };
            let mut row = widget::row::with_capacity(3)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .push(
                    widget::text_input("2026-12-31", date.to_owned())
                        .on_input(move |t| send(on_date(t)))
                        .width(Length::FillPortion(3)),
                )
                .push(
                    widget::button::icon(icon::from_name("x-office-calendar-symbolic"))
                        .tooltip(fl!("event-pick-date"))
                        .on_press(send(FormMsg::Pick(which))),
                );
            if !form.all_day {
                row = row.push(
                    widget::text_input("09:00", time.to_owned())
                        .on_input(move |t| send(on_time(t)))
                        .width(Length::FillPortion(2)),
                );
            }
            let mut column = widget::column::with_capacity(2)
                .spacing(spacing.space_xxs)
                .push(row);
            if let Some((open, shown)) = form.picking
                && open == which
            {
                let selected = parse_date(date).unwrap_or(shown);
                column = column.push(
                    widget::container(super::calendar::month_picker(
                        shown,
                        selected,
                        week_start,
                        move |day| send(FormMsg::PickDay(day)),
                        move |month| send(FormMsg::PickMonth(month)),
                    ))
                    .padding(spacing.space_xs)
                    .class(cosmic::theme::Container::Card),
                );
            }
            column
        };
        column = column
            .push(
                widget::column::with_capacity(2)
                    .spacing(spacing.space_xxxs)
                    .push(label(fl!("event-starts")))
                    .push(when(Which::Start, &form.start_date, &form.start_time)),
            )
            .push(
                widget::column::with_capacity(2)
                    .spacing(spacing.space_xxxs)
                    .push(label(fl!("event-ends")))
                    .push(when(Which::End, &form.end_date, &form.end_time)),
            )
            .push(
                widget::text_input(fl!("event-location"), &form.location)
                    .leading_icon(icon::from_name("mark-location-symbolic").size(16).into())
                    .on_input(move |t| send(FormMsg::Location(t))),
            )
            .push(
                widget::column::with_capacity(2)
                    .spacing(spacing.space_xxxs)
                    .push(label(fl!("event-notes")))
                    .push(
                        cosmic::iced::widget::text_editor(&form.notes)
                            .on_action(move |a| send(FormMsg::Notes(a)))
                            .height(Length::Fixed(120.0))
                            .padding(spacing.space_xs),
                    ),
            )
            .push({
                // The people invited, and a field to add more.
                let mut guests = widget::column::with_capacity(form.guests.len() + 2)
                    .spacing(spacing.space_xxs)
                    .push(label(fl!("event-guests-label")));
                for (i, guest) in form.guests.iter().enumerate() {
                    guests = guests.push(
                        widget::row::with_capacity(2)
                            .spacing(spacing.space_xs)
                            .align_y(Alignment::Center)
                            .push(
                                widget::text::body(guest.display().into_owned())
                                    .width(Length::Fill),
                            )
                            .push(
                                widget::button::icon(icon::from_name("window-close-symbolic"))
                                    .tooltip(fl!("event-remove-guest"))
                                    .on_press(send(FormMsg::RemoveGuest(i))),
                            ),
                    );
                }
                guests.push(
                    widget::text_input(fl!("event-add-guest"), &form.guest_input)
                        .leading_icon(icon::from_name("contact-new-symbolic").size(16).into())
                        .on_input(move |t| send(FormMsg::GuestInput(t)))
                        .on_submit(move |_| send(FormMsg::AddGuest)),
                )
            })
            .push(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_s)
                    .push(
                        widget::column::with_capacity(2)
                            .spacing(spacing.space_xxxs)
                            .width(Length::FillPortion(1))
                            .push(label(fl!("event-reminder")))
                            .push(widget::dropdown(
                                &form.alarm_labels,
                                Some(form.alarm),
                                move |i| send(FormMsg::Alarm(i)),
                            )),
                    )
                    .push(
                        widget::column::with_capacity(2)
                            .spacing(spacing.space_xxxs)
                            .width(Length::FillPortion(1))
                            .push(label(fl!("event-repeat")))
                            .push(widget::dropdown(
                                &form.repeat_labels,
                                Some(form.repeat),
                                move |i| send(FormMsg::Repeat(i)),
                            )),
                    ),
            );
        if let Some(error) = &form.error {
            column =
                column.push(widget::text::body(error.clone()).class(cosmic::theme::Text::Accent));
        }
        let save = |label: String, scope: Scope| {
            widget::button::suggested(label)
                .on_press_maybe((!form.saving).then_some(Message::Calendar(CalMsg::Save(scope))))
        };
        let recurring = form
            .original
            .as_ref()
            .is_some_and(|i| i.recurrence.is_some());
        let mut buttons = widget::row::with_capacity(3).spacing(spacing.space_xs);
        if recurring {
            buttons = buttons
                .push(save(fl!("event-save-one"), Scope::One))
                .push(save(fl!("event-save-all"), Scope::All));
        } else {
            buttons = buttons.push(save(fl!("event-save"), Scope::All));
        }
        buttons = buttons.push(
            widget::button::standard(fl!("cancel")).on_press(Message::Calendar(CalMsg::CloseForm)),
        );
        column = column.push(buttons);
        if form.saving {
            column = column.push(widget::text::caption(fl!("event-saving")));
        }
        widget::scrollable(column).into()
    }
}

fn change_task(
    service: mail_core::MailService,
    account: AccountId,
    change: EventChange,
) -> Task<Message> {
    let wording = InviteWording {
        invitation: fl!("invitation-subject"),
        updated: fl!("invitation-updated-subject"),
        cancelled: fl!("invitation-cancelled-subject"),
        not_sent: fl!("invitation-not-sent"),
    };
    cosmic::task::future(async move {
        let result = service
            .change_event(account, change, &wording)
            .await
            .map_err(|e| e.to_string());
        Message::Calendar(CalMsg::Saved(result))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_as_people_type_them() {
        let t = |h, m| NaiveTime::from_hms_opt(h, m, 0);
        assert_eq!(parse_time("9"), t(9, 0));
        assert_eq!(parse_time("9:30"), t(9, 30));
        assert_eq!(parse_time(" 14:05 "), t(14, 5));
        assert_eq!(parse_time("0930"), t(9, 30));
        assert_eq!(parse_time("25:00"), None);
        assert_eq!(
            parse_date("2026-12-31"),
            NaiveDate::from_ymd_opt(2026, 12, 31)
        );
        assert_eq!(parse_date("31/12/2026"), None);
    }
}
