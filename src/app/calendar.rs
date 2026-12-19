// SPDX-License-Identifier: GPL-3.0-only

//! The Calendar tab: every account's calendars by month or week, with a
//! small month and the list of calendars beside them, and an event's
//! details in the side panel. Events are read a month at a time (the
//! six weeks the month view shows) and kept until refreshed.

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone, Timelike, Weekday};
use cosmic::app::Task;
use cosmic::iced::{Alignment, Color, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::caldav::{AccountCalendar, AgendaItem};
use mail_core::calendar::PartStat;
use mail_core::calendar::edit::Scope;

use super::{App, Drawer, Message};
use crate::fl;

/// The mail or the calendar, switched in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Mail,
    Calendar,
}

/// How the calendar shows its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalView {
    #[default]
    Month,
    Week,
    Day,
}

/// A month, as the key its events are kept under.
type MonthKey = (i32, u32);

#[derive(Debug, Default)]
pub struct CalendarState {
    pub view: CalView,
    /// The day the views are about; `None` until the tab first opens.
    pub anchor: Option<NaiveDate>,
    /// Each month's events (its whole six-week grid), once read.
    months: HashMap<MonthKey, Result<Vec<AgendaItem>, String>>,
    loading: HashSet<MonthKey>,
    /// Discards answers asked for before a refresh.
    generation: u64,
    /// The calendars, as last read.
    calendars: Vec<AccountCalendar>,
    /// The event shown in the side panel.
    pub selected: Option<AgendaItem>,
    /// Its notes, as drawn.
    notes: Vec<mail_core::document::Block>,
    /// The event being added or changed.
    pub form: Option<super::event_form::EventForm>,
    /// Asking whether to delete the selected event.
    pub confirm_delete: bool,
    pub deleting: bool,
    pub delete_error: Option<String>,
    /// An event being dragged to another time.
    pub drag: Option<Drag>,
}

/// Dragging an event in the week or the day.
#[derive(Debug)]
pub struct Drag {
    item: AgendaItem,
    /// Where the pointer was first seen.
    origin: Option<(f32, f32)>,
    /// How far a day is, across.
    day_width: f32,
    /// Moved further than a click.
    moved: bool,
    /// The event at its new time, as shown.
    preview: Option<AgendaItem>,
    /// Being saved: no longer following the pointer.
    saving: bool,
}

impl Drag {
    pub fn following(&self) -> bool {
        !self.saving
    }
}

#[derive(Debug, Clone)]
pub enum CalMsg {
    View(CalView),
    /// Back or on by a month (month view) or a week.
    Step(i32),
    Today,
    /// Makes this the day the views are about.
    Pick(NaiveDate),
    /// Shows this day's week.
    OpenDay(NaiveDate),
    Loaded(
        u64,
        MonthKey,
        Result<(Vec<AccountCalendar>, Vec<AgendaItem>), String>,
    ),
    /// Shows or hides a calendar's events.
    Toggle(String),
    Open(Box<AgendaItem>),
    Refresh,
    /// A new event: on this day (or the one on show), at this hour (or
    /// the next).
    New(Option<NaiveDate>, Option<u32>),
    Edit(Box<AgendaItem>),
    Form(super::event_form::FormMsg),
    Save(Scope),
    CloseForm,
    /// How many guests were emailed, or why it failed.
    Saved(Result<usize, String>),
    /// Asks (or stops asking) whether to delete the selected event.
    AskDelete(bool),
    Delete(Scope),
    /// The pointer went down on an event.
    DragStart(Box<AgendaItem>),
    /// The pointer moved (window position).
    DragMove(f32, f32),
    /// The pointer came up.
    DragEnd,
}

/// Height of an hour in the week view.
const HOUR: f32 = 48.0;
/// Width of the hours' labels beside the week and the day.
const GUTTER: f32 = 48.0;
/// Width of the week numbers beside the month.
const WEEK_NUMBER: f32 = 28.0;
/// Height of a date in the month, and of the day names above.
const DATE_HEIGHT: f32 = 24.0;
/// Between the month's events, one above the other.
const EVENT_GAP: f32 = 2.0;
/// Width the calendar's header needs on one line: New event, Today and
/// the arrows, a title, refresh and Month · Week · Day.
const TOOLBAR_ONE_LINE: f32 = 860.0;
/// Height of an event bar across days.
const BAR_HEIGHT: f32 = 20.0;
/// How much of its colour an event keeps once it is over.
const FADED: f32 = 0.3;
/// For calendars without a colour of their own.
const PALETTE: [[u8; 3]; 6] = [
    [0x3d, 0x7e, 0xd9],
    [0x2a, 0x9d, 0x8f],
    [0xe7, 0x6f, 0x51],
    [0x8e, 0x5c, 0xc4],
    [0xd6, 0x4f, 0x7a],
    [0xc2, 0x8a, 0x1e],
];

impl App {
    pub(super) fn week_start(&self) -> Weekday {
        if self.settings.week_starts_sunday {
            Weekday::Sun
        } else {
            Weekday::Mon
        }
    }

    fn anchor(&self) -> NaiveDate {
        self.calendar
            .anchor
            .unwrap_or_else(|| Local::now().date_naive())
    }

    /// Switches between the mail and the calendar.
    pub(super) fn show_section(&mut self, section: Section) -> Task<Message> {
        self.section = section;
        if section == Section::Mail {
            if self.drawer == Some(Drawer::Event) {
                self.drawer = None;
                self.core.set_show_context(false);
            }
            return Task::none();
        }
        if self.calendar.anchor.is_none() {
            self.calendar.anchor = Some(Local::now().date_naive());
        }
        Task::batch([self.load_month(), self.scroll_week()])
    }

    pub(super) fn on_calendar(&mut self, msg: CalMsg) -> Task<Message> {
        let anchor = self.anchor();
        match msg {
            CalMsg::View(view) => self.calendar.view = view,
            CalMsg::Step(n) => {
                let next = match self.calendar.view {
                    CalView::Month => add_months(first_of_month(anchor), n),
                    CalView::Week => anchor + Duration::weeks(n.into()),
                    CalView::Day => anchor + Duration::days(n.into()),
                };
                self.calendar.anchor = Some(next);
            }
            CalMsg::Today => self.calendar.anchor = Some(Local::now().date_naive()),
            CalMsg::Pick(day) => self.calendar.anchor = Some(day),
            CalMsg::OpenDay(day) => {
                self.calendar.anchor = Some(day);
                self.calendar.view = CalView::Week;
            }
            CalMsg::Loaded(generation, key, result) => {
                if generation != self.calendar.generation {
                    return Task::none();
                }
                self.calendar.loading.remove(&key);
                let result = result.map(|(calendars, items)| {
                    self.calendar.calendars = calendars;
                    items
                });
                self.calendar.months.insert(key, result);
                return self.scroll_week();
            }
            CalMsg::Toggle(id) => {
                let hidden = &mut self.settings.hidden_calendars;
                match hidden.iter().position(|h| *h == id) {
                    Some(i) => {
                        hidden.remove(i);
                    }
                    None => hidden.push(id),
                }
                self.settings.save();
                return Task::none();
            }
            CalMsg::New(day, hour) => return self.new_event(day, hour),
            CalMsg::Edit(item) => return self.edit_event(*item),
            CalMsg::Form(msg) => return self.on_event_form(msg),
            CalMsg::Save(scope) => return self.save_event(scope),
            CalMsg::CloseForm => {
                self.calendar.form = None;
                // Back to the event it came from, if any.
                self.drawer = self.calendar.selected.as_ref().map(|_| Drawer::Event);
                self.core.set_show_context(self.drawer.is_some());
                return Task::none();
            }
            CalMsg::Saved(result) => return self.on_event_saved(result),
            CalMsg::AskDelete(on) => {
                self.calendar.confirm_delete = on;
                self.calendar.delete_error = None;
                return Task::none();
            }
            CalMsg::Delete(scope) => return self.delete_event(scope),
            CalMsg::DragStart(item) => {
                let days = match self.calendar.view {
                    CalView::Week => 7.0,
                    _ => 1.0,
                };
                // The hours' width: the window less the bar of spaces,
                // the small month, the margins and the hours' labels.
                let spacing = cosmic::theme::spacing();
                let sidebar = if self.core.is_condensed() || self.drawer.is_some() {
                    0.0
                } else {
                    self.settings.sidebar_width + super::SPLITTER
                };
                let used = super::layout::RAIL
                    + sidebar
                    + 16.0
                    + 2.0 * f32::from(spacing.space_s)
                    + GUTTER
                    + 12.0;
                self.calendar.drag = Some(Drag {
                    item: *item,
                    origin: None,
                    day_width: ((self.window_width - used) / days).max(40.0),
                    moved: false,
                    preview: None,
                    saving: false,
                });
                return Task::none();
            }
            CalMsg::DragMove(x, y) => {
                let view = self.calendar.view;
                if let Some(drag) = self.calendar.drag.as_mut().filter(|d| !d.saving) {
                    let (ox, oy) = *drag.origin.get_or_insert((x, y));
                    let (dx, dy) = (x - ox, y - oy);
                    if dx.abs() > 4.0 || dy.abs() > 4.0 {
                        drag.moved = true;
                    }
                    if drag.moved {
                        let minutes = ((dy / HOUR * 60.0 / 15.0).round() as i64) * 15;
                        let days = if view == CalView::Week {
                            (dx / drag.day_width).round() as i64
                        } else {
                            0
                        };
                        let delta = Duration::days(days) + Duration::minutes(minutes);
                        drag.preview = Some(moved(&drag.item, delta));
                    }
                }
                return Task::none();
            }
            CalMsg::DragEnd => {
                let Some(drag) = self.calendar.drag.as_mut().filter(|d| !d.saving) else {
                    return Task::none();
                };
                if !drag.moved {
                    let item = drag.item.clone();
                    self.calendar.drag = None;
                    return self.on_calendar(CalMsg::Open(Box::new(item)));
                }
                let Some(preview) = drag.preview.clone().filter(|p| p.start != drag.item.start)
                else {
                    self.calendar.drag = None;
                    return Task::none();
                };
                drag.saving = true;
                let item = drag.item.clone();
                return self.save_move(&item, &preview);
            }
            CalMsg::Open(item) => {
                self.calendar.confirm_delete = false;
                self.calendar.delete_error = None;
                self.calendar.notes = item
                    .description
                    .as_deref()
                    .map(mail_core::notes::blocks)
                    .unwrap_or_default();
                self.calendar.selected = Some(*item);
                self.form = None;
                self.settings_open = false;
                self.drawer = Some(Drawer::Event);
                self.core.set_show_context(true);
                return Task::none();
            }
            CalMsg::Refresh => {
                self.calendar.months.clear();
                self.calendar.loading.clear();
                self.calendar.generation += 1;
            }
        }
        Task::batch([self.load_month(), self.scroll_week()])
    }

    /// Scrolls the week's hours to the morning (or its first event).
    fn scroll_week(&self) -> Task<Message> {
        let anchor = self.anchor();
        let days = match self.calendar.view {
            CalView::Month => return Task::none(),
            CalView::Week => week_of(anchor, self.week_start()),
            CalView::Day => vec![anchor],
        };
        let items = match self.calendar.months.get(&(anchor.year(), anchor.month())) {
            Some(Ok(items)) => items.as_slice(),
            _ => &[],
        };
        cosmic::iced::widget::scrollable::scroll_to(
            week_scroll_id(),
            cosmic::iced::widget::scrollable::AbsoluteOffset {
                x: None,
                y: Some(morning_offset(items, &days)),
            },
        )
    }

    /// Reads the events of the month on show, unless they are here or
    /// on their way.
    fn load_month(&mut self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let anchor = self.anchor();
        let key = (anchor.year(), anchor.month());
        if self.calendar.months.contains_key(&key) || !self.calendar.loading.insert(key) {
            return Task::none();
        }
        let days = month_grid(anchor, self.week_start());
        let from = local_midnight(days[0]);
        let to = local_midnight(days[days.len() - 1] + Duration::days(1));
        let generation = self.calendar.generation;
        cosmic::task::future(async move {
            let result = service
                .calendar_range(from, to)
                .await
                .map_err(|e| e.to_string());
            Message::Calendar(CalMsg::Loaded(generation, key, result))
        })
    }

    /// The events kept for the month on show, without hidden calendars'.
    fn visible_items(&self) -> Option<Result<Vec<&AgendaItem>, &str>> {
        let anchor = self.anchor();
        let found = self.calendar.months.get(&(anchor.year(), anchor.month()))?;
        Some(match found {
            Ok(items) => Ok(items
                .iter()
                .filter(|i| !self.settings.hidden_calendars.contains(&i.calendar))
                .collect()),
            Err(e) => Err(e.as_str()),
        })
    }

    pub(super) fn calendar_info(&self, id: &str) -> Option<&AccountCalendar> {
        self.calendar.calendars.iter().find(|c| c.id == id)
    }

    /// The calendars new events can go in, shown ones first.
    pub(super) fn writable_calendars(&self) -> Vec<&AccountCalendar> {
        let hidden = |c: &&AccountCalendar| self.settings.hidden_calendars.contains(&c.id);
        let mut found: Vec<&AccountCalendar> = self
            .calendar
            .calendars
            .iter()
            .filter(|c| c.writable)
            .collect();
        found.sort_by_key(|c| hidden(c));
        found
    }

    /// A calendar's name, with its account's address when there are
    /// several accounts.
    pub(super) fn calendar_label(&self, calendar: &AccountCalendar) -> String {
        match self.accounts.iter().find(|a| a.id == calendar.account) {
            Some(account) if self.accounts.len() > 1 => {
                format!("{} · {}", calendar.name, account.config.email)
            }
            _ => calendar.name.clone(),
        }
    }

    fn calendar_color(&self, id: &str) -> Color {
        let found = self.calendar.calendars.iter().position(|c| c.id == id);
        let [r, g, b] = found
            .and_then(|i| self.calendar.calendars[i].color)
            .unwrap_or(PALETTE[found.unwrap_or(0) % PALETTE.len()]);
        Color::from_rgb8(r, g, b)
    }

    /// The Calendar tab: the small month and the calendars, and the month
    /// or the week.
    pub(super) fn calendar_page(&self) -> Element<'_, Message> {
        let main = super::pane(self.calendar_main()).width(Length::Fill);
        let mut row = widget::row::with_capacity(2).spacing(super::SPLITTER);
        // With an event open beside it, the calendar keeps the room.
        if !self.core.is_condensed() && self.drawer.is_none() {
            row = row.push(
                super::pane(self.calendar_sidebar())
                    .width(Length::Fixed(self.settings.sidebar_width)),
            );
        }
        widget::toaster::toaster(&self.toasts, row.push(main).padding(super::PANES_PADDING))
    }

    fn calendar_main(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let anchor = self.anchor();
        let title = match self.calendar.view {
            CalView::Month => anchor.format("%B %Y").to_string(),
            CalView::Week => {
                let days = week_of(anchor, self.week_start());
                let (first, last) = (days[0], days[6]);
                if first.month() == last.month() {
                    format!("{} – {}", first.format("%B %-d"), last.format("%-d, %Y"))
                } else {
                    format!("{} – {}", first.format("%b %-d"), last.format("%b %-d, %Y"))
                }
            }
            CalView::Day => anchor.format("%A, %B %-d, %Y").to_string(),
        };
        // Month, Week and Day as one segmented control.
        let view_button = |label: String, view: CalView| {
            let on = self.calendar.view == view;
            widget::button::custom(widget::text::body(label).font(if on {
                cosmic::font::semibold()
            } else {
                cosmic::font::default()
            }))
            .class(segment(on))
            .padding([spacing.space_xxs, spacing.space_s])
            .on_press(Message::Calendar(CalMsg::View(view)))
        };
        let views = widget::container(
            widget::row::with_capacity(3)
                .spacing(2)
                .push(view_button(fl!("calendar-month"), CalView::Month))
                .push(view_button(fl!("calendar-week"), CalView::Week))
                .push(view_button(fl!("calendar-day"), CalView::Day)),
        )
        .padding(3)
        .class(segments());
        let loading = self
            .calendar
            .loading
            .contains(&(anchor.year(), anchor.month()));
        let can_add = !self.writable_calendars().is_empty();
        // The calendar's own width: the window less the spaces bar, the
        // calendars beside it and the padding.
        let mut room = self.window_width - super::layout::RAIL - 16.0;
        if !self.core.is_condensed() && self.drawer.is_none() {
            room -= self.settings.sidebar_width + super::SPLITTER;
        }
        // Too narrow for everything on one line: the views go below.
        let two_lines = room < TOOLBAR_ONE_LINE;
        let new_event = if two_lines {
            widget::button::icon(icon::from_name("list-add-symbolic"))
                .class(cosmic::theme::Button::Suggested)
                .tooltip(fl!("event-new"))
                .on_press_maybe(can_add.then_some(Message::Calendar(CalMsg::New(None, None))))
                .into()
        } else {
            Element::from(
                widget::button::suggested(fl!("event-new"))
                    .leading_icon(icon::from_name("list-add-symbolic"))
                    .on_press_maybe(can_add.then_some(Message::Calendar(CalMsg::New(None, None)))),
            )
        };
        let refresh = widget::button::icon(icon::from_name("view-refresh-symbolic"))
            .tooltip(fl!("agenda-refresh"))
            .on_press_maybe((!loading).then_some(Message::Calendar(CalMsg::Refresh)));
        let mut toolbar = widget::row::with_capacity(9)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(new_event)
            .push(widget::space::horizontal().width(Length::Fixed(spacing.space_s.into())))
            .push(
                widget::button::standard(fl!("calendar-today"))
                    .on_press(Message::Calendar(CalMsg::Today)),
            )
            .push(
                widget::row::with_capacity(2)
                    .push(
                        widget::button::icon(icon::from_name("go-previous-symbolic"))
                            .tooltip(fl!("calendar-previous"))
                            .on_press(Message::Calendar(CalMsg::Step(-1))),
                    )
                    .push(
                        widget::button::icon(icon::from_name("go-next-symbolic"))
                            .tooltip(fl!("calendar-next"))
                            .on_press(Message::Calendar(CalMsg::Step(1))),
                    ),
            )
            // The title gives way first: cut off at its end rather than
            // pushing the buttons out of the window.
            .push(
                widget::container(
                    widget::text::title3(title)
                        .wrapping(cosmic::iced::widget::text::Wrapping::None),
                )
                .width(Length::Fill)
                .clip(true),
            )
            .push_maybe(loading.then(|| widget::text::caption(fl!("agenda-loading"))));
        // On the right, as calendars have them. An event open beside the
        // calendar covers them until it is closed.
        let toolbar: Element<'_, Message> = if two_lines {
            widget::column::with_capacity(2)
                .spacing(spacing.space_xs)
                .push(toolbar)
                .push(
                    widget::row::with_capacity(3)
                        .spacing(spacing.space_xs)
                        .align_y(Alignment::Center)
                        .push(views)
                        .push(widget::space::horizontal())
                        .push(refresh),
                )
                .into()
        } else {
            toolbar = toolbar.push(refresh).push(views);
            toolbar.into()
        };
        let body: Element<'_, Message> = match self.visible_items() {
            Some(Err(e)) => widget::container(widget::text::body(fl!(
                "agenda-failed",
                error = e.to_owned()
            )))
            .center(Length::Fill)
            .into(),
            found => {
                let items = found.and_then(Result::ok).unwrap_or_default();
                match self.calendar.view {
                    CalView::Month => self.month_view(&items),
                    CalView::Week => self.time_view(&items, week_of(anchor, self.week_start())),
                    CalView::Day => self.time_view(&items, vec![anchor]),
                }
            }
        };
        widget::column::with_capacity(2)
            .spacing(spacing.space_s)
            .padding(spacing.space_s)
            .push(toolbar)
            .push(body)
            .into()
    }

    fn weekday_headings(&self, days: &[NaiveDate]) -> Element<'_, Message> {
        let mut row = widget::row::with_capacity(7);
        for day in days.iter().take(7) {
            row = row.push(
                widget::container(
                    widget::text::caption_heading(day.format("%a").to_string().to_uppercase())
                        .class(muted()),
                )
                .center_x(Length::FillPortion(1))
                .center_y(Length::Fixed(DATE_HEIGHT)),
            );
        }
        row.into()
    }

    /// The month as one card: the weeks it needs, with as many events as
    /// their height has room for.
    fn month_view<'a>(&'a self, items: &[&'a AgendaItem]) -> Element<'a, Message> {
        let days = month_weeks(self.anchor(), self.week_start());
        let items = items.to_vec();
        let card = cosmic::iced::widget::responsive(move |size| {
            let weeks = days.len() / 7;
            let height = (size.height - DATE_HEIGHT) / weeks as f32;
            let mut grid = widget::column::with_capacity(weeks + 1).push(
                widget::row::with_capacity(2)
                    .push(widget::space::horizontal().width(Length::Fixed(WEEK_NUMBER)))
                    .push(self.weekday_headings(&days)),
            );
            for week in days.chunks(7) {
                grid = grid.push(self.month_week(&items, week, event_rows(height)));
            }
            grid.into()
        });
        widget::container(card).class(month_card()).into()
    }

    /// A week of the month, with `rows` rows for its events.
    fn month_week<'a>(
        &'a self,
        items: &[&'a AgendaItem],
        week: &[NaiveDate],
        rows: usize,
    ) -> Element<'a, Message> {
        let anchor = self.anchor();
        let today = Local::now().date_naive();
        let can_add = !self.writable_calendars().is_empty();

        // Below: the lines between the days, and a click adds an event.
        let mut cells = widget::row::with_capacity(7);
        for &day in week {
            let mut cell = widget::mouse_area(
                widget::container(widget::Space::new())
                    .width(Length::Fill)
                    .height(Length::Fill),
            );
            if can_add {
                cell = cell.on_press(Message::Calendar(CalMsg::New(Some(day), None)));
            }
            cells = cells.push(
                widget::row::with_capacity(2)
                    .push(line(Length::Fixed(1.0), Length::Fill))
                    .push(cell)
                    .width(Length::FillPortion(1)),
            );
        }

        // Above: the dates, then the events row by row.
        let mut dates = widget::row::with_capacity(7);
        for &day in week {
            // The first of a month says which.
            let label = day.format(if day.day() == 1 { "%-d %b" } else { "%-d" });
            let label = widget::text::body(label.to_string());
            let label = if day == today {
                label
            } else if day.month() == anchor.month() {
                label.class(plain())
            } else {
                label.class(muted())
            };
            let date = widget::button::custom(
                widget::container(label)
                    .center_y(Length::Fill)
                    .padding([0, 6]),
            )
            .class(if day == today {
                cosmic::theme::Button::Suggested
            } else {
                super::layout::rail_button()
            })
            .padding(0)
            .height(Length::Fixed(DATE_HEIGHT))
            .on_press(Message::Calendar(CalMsg::OpenDay(day)));
            dates = dates.push(widget::container(date).center_x(Length::FillPortion(1)));
        }

        // Whole-day and many-day events are bars across their days; the
        // others take the rows those leave free on their day.
        let bars = week_bars(items, week, |i| i.all_day() || many_days(i));
        let timed: Vec<Vec<&AgendaItem>> = week
            .iter()
            .map(|day| {
                items
                    .iter()
                    .copied()
                    .filter(|i| !(i.all_day() || many_days(i)))
                    .filter(|i| mail_core::caldav::days_of(i, &[*day]).contains(day))
                    .collect()
            })
            .collect();
        let counts: Vec<usize> = timed.iter().map(Vec::len).collect();
        let (shown, places) = fit(&bars, &counts, rows);
        let mut spans: Vec<Vec<Span<'a>>> = (0..rows).map(|_| Vec::new()).collect();
        for (bar, _) in bars.iter().zip(&shown).filter(|(_, shown)| **shown) {
            spans[bar.lane].push((bar.first, bar.last, self.event_bar(bar)));
        }
        for (col, place) in places.iter().enumerate() {
            for (&row, item) in place.rows.iter().zip(&timed[col]) {
                spans[row].push((col, col, self.event_chip(item, week[col])));
            }
            if place.more > 0 {
                let more = widget::text::caption_heading(fl!("calendar-more", count = place.more));
                let more = widget::button::custom(more.class(plain()))
                    .class(super::layout::rail_button())
                    .padding([1, 6])
                    .width(Length::Fill)
                    .on_press(Message::Calendar(CalMsg::OpenDay(week[col])));
                spans[rows - 1].push((col, col, more.into()));
            }
        }
        let mut layers = widget::column::with_capacity(rows + 1)
            .spacing(EVENT_GAP)
            .padding([4, 0, 0, 0])
            .push(dates);
        for row in spans {
            layers = layers.push(span_row(row, week.len()));
        }

        // Level with the dates.
        let number = widget::container(
            widget::container(week_label(week))
                .center_x(Length::Fill)
                .center_y(Length::Fixed(DATE_HEIGHT)),
        )
        .width(Length::Fixed(WEEK_NUMBER))
        .padding([4, 0, 0, 0]);
        widget::column::with_capacity(2)
            .push(line(Length::Fill, Length::Fixed(1.0)))
            .push(
                widget::row::with_capacity(2)
                    .push(number)
                    .push(cosmic::iced::widget::stack![cells, layers])
                    .height(Length::Fill),
            )
            .height(Length::FillPortion(1))
            .clip(true)
            .into()
    }

    /// One lane of bars across `width` days.
    fn lane_row<'a>(&'a self, bars: &[Bar<'a>], lane: usize, width: usize) -> Element<'a, Message> {
        let spans = bars
            .iter()
            .filter(|b| b.lane == lane)
            .map(|b| (b.first, b.last, self.event_bar(b)))
            .collect();
        span_row(spans, width)
    }

    /// A whole-day or many-day event as one bar across its days, square at
    /// a side where it goes on into the week before or after.
    fn event_bar<'a>(&'a self, bar: &Bar<'a>) -> Element<'a, Message> {
        let item = bar.item;
        let color = self.calendar_color(&item.calendar);
        let over = is_over(item, chrono::Utc::now());
        let (left, right) = (
            if bar.before { 0.0 } else { 4.0 },
            if bar.after { 0.0 } else { 4.0 },
        );
        let label = if item.all_day() || bar.before {
            title_of(item)
        } else {
            // A timed one starting here: its time first.
            let (start, _) = item.span();
            format!(
                "{} {}",
                start.with_timezone(&Local).format("%H:%M"),
                title_of(item)
            )
        };
        let content = widget::container(
            widget::text::caption(label).wrapping(cosmic::iced::widget::text::Wrapping::None),
        )
        .padding([1, 6])
        .width(Length::Fill)
        .height(Length::Fill)
        .clip(true)
        .class(cosmic::theme::Container::custom(move |theme| {
            let (background, text) = if over {
                // Solid, so that the days' lines do not show through.
                let card = theme.cosmic().bg_component_color().into();
                (mix(card, color, FADED), text_color(theme, 0.6))
            } else {
                (color, on_color(color))
            };
            cosmic::iced::widget::container::Style {
                background: Some(background.into()),
                text_color: Some(text),
                border: cosmic::iced::Border {
                    radius: [left, right, right, left].into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }));
        widget::button::custom(content)
            .class(cosmic::theme::Button::Text)
            .padding(0)
            .width(Length::Fill)
            .height(Length::Fill)
            .on_press(Message::Calendar(CalMsg::Open(Box::new(item.clone()))))
            .into()
    }

    /// An event at a time in a month's day: a coloured dot, the time and
    /// what it is; quieter once it is over.
    fn event_chip<'a>(&'a self, item: &'a AgendaItem, day: NaiveDate) -> Element<'a, Message> {
        let over = is_over(item, chrono::Utc::now());
        let color = self.calendar_color(&item.calendar);
        let text = |label: String| {
            widget::text::caption(label)
                .class(if over { muted() } else { plain() })
                .wrapping(cosmic::iced::widget::text::Wrapping::None)
        };
        let start = item.span().0.with_timezone(&Local);
        // An event that began the day before shows from midnight.
        let time = (start.date_naive() >= day).then(|| text(start.format("%H:%M").to_string()));
        let content = widget::row::with_capacity(3)
            .spacing(4)
            .align_y(Alignment::Center)
            .push(dot(if over { faded(color) } else { color }, 8.0))
            .push_maybe(time)
            .push(text(title_of(item)));
        widget::button::custom(
            widget::container(content)
                .center_y(Length::Fill)
                .width(Length::Fill)
                .padding([0, 6])
                .clip(true),
        )
        .class(super::layout::rail_button())
        .padding(0)
        .width(Length::Fill)
        .height(Length::Fill)
        .on_press(Message::Calendar(CalMsg::Open(Box::new(item.clone()))))
        .into()
    }

    /// The week or the day: whole-day events above, and the hours.
    fn time_view<'a>(
        &'a self,
        items: &[&'a AgendaItem],
        days: Vec<NaiveDate>,
    ) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let today = Local::now().date_naive();
        let can_add = !self.writable_calendars().is_empty();

        // Day names, then the whole-day events.
        let mut names = widget::row::with_capacity(8)
            .align_y(Alignment::Center)
            .push(widget::container(week_label(&days)).center_x(Length::Fixed(GUTTER)));
        let bars = week_bars(items, &days, AgendaItem::all_day);
        let lanes = bars.iter().map(|b| b.lane + 1).max().unwrap_or(0);
        let mut all_day = widget::column::with_capacity(lanes).spacing(2);
        for lane in 0..lanes {
            all_day = all_day.push(
                widget::row::with_capacity(2)
                    .push(widget::space::horizontal().width(Length::Fixed(GUTTER)))
                    .push(self.lane_row(&bars, lane, days.len())),
            );
        }
        for &day in &days {
            // Today's date stands in a filled accent pill, as calendars
            // mark it; the other days in the ordinary text colour.
            let number = widget::container(widget::text::heading(day.format("%-d").to_string()))
                .padding([0, 6])
                .class(today_pill(day == today));
            let heading = widget::row::with_capacity(2)
                .spacing(spacing.space_xxs)
                .align_y(cosmic::iced::Alignment::Center)
                .push(widget::text::heading(day.format("%a").to_string()))
                .push(number);
            names = names.push(
                widget::button::custom(heading)
                    .class(super::layout::rail_button())
                    .on_press(Message::Calendar(CalMsg::Pick(day)))
                    .width(Length::FillPortion(1)),
            );
        }

        // The hours, and each day's timed events.
        let mut hours = widget::column::with_capacity(24).width(Length::Fixed(GUTTER));
        for hour in 0..24 {
            hours = hours.push(
                widget::container(widget::text::caption(format!("{hour:02}:00")))
                    .height(Length::Fixed(HOUR))
                    .padding([0, spacing.space_xxs]),
            );
        }
        let mut grid = widget::row::with_capacity(8).push(hours);
        for &day in &days {
            let lines = (0..24).fold(widget::column::with_capacity(24), |column, hour| {
                let slot = widget::mouse_area(
                    widget::container(widget::space::vertical().height(Length::Fixed(HOUR - 1.0)))
                        .width(Length::Fill)
                        .class(cosmic::theme::Container::custom(|theme| {
                            cosmic::iced::widget::container::Style {
                                border: cosmic::iced::Border {
                                    width: 0.5,
                                    color: theme.cosmic().bg_divider().into(),
                                    ..Default::default()
                                },
                                ..Default::default()
                            }
                        })),
                );
                // A click in an empty hour adds an event there.
                let slot = if can_add {
                    slot.on_press(Message::Calendar(CalMsg::New(Some(day), Some(hour))))
                } else {
                    slot
                };
                column.push(slot)
            });
            // The event being dragged shows at its new time.
            let preview = self.calendar.drag.as_ref().and_then(|d| {
                let shown = d.preview.as_ref()?;
                Some((&d.item, shown))
            });
            let timed: Vec<&AgendaItem> = items
                .iter()
                .copied()
                .filter(|i| !i.all_day())
                .map(|i| match preview {
                    Some((dragged, shown)) if same_occurrence(i, dragged) => shown,
                    _ => i,
                })
                .collect();
            let events = self.day_column(&timed, day);
            grid = grid.push(
                cosmic::iced::widget::Stack::with_children(vec![lines.into(), events])
                    .width(Length::FillPortion(1)),
            );
        }
        widget::column::with_capacity(3)
            .spacing(spacing.space_xxs)
            .push(names)
            .push(all_day)
            .push(
                widget::scrollable(grid)
                    .id(week_scroll_id())
                    .height(Length::Fill),
            )
            .into()
    }

    /// One day of the week view: its timed events placed by the hour,
    /// overlapping ones side by side.
    fn day_column<'a>(&'a self, items: &[&'a AgendaItem], day: NaiveDate) -> Element<'a, Message> {
        let start_of_day = local_midnight(day);
        let end_of_day = local_midnight(day + Duration::days(1));
        // Minutes from midnight, clipped to the day; at least 20 tall.
        let mut placed: Vec<(i64, i64, &AgendaItem)> = items
            .iter()
            .filter_map(|item| {
                let (start, end) = item.span();
                if end <= start_of_day || start >= end_of_day {
                    return None;
                }
                let from = (start.max(start_of_day) - start_of_day).num_minutes();
                let to = (end.min(end_of_day) - start_of_day).num_minutes();
                Some((from, to.max(from + 20), *item))
            })
            .collect();
        placed.sort_by_key(|(from, to, _)| (*from, -to));
        let px = |minutes: i64| minutes as f32 * HOUR / 60.0;
        // Events that overlap, directly or through others, share the
        // width; each goes in the first lane of its group free by its
        // start.
        let mut column = widget::column::with_capacity(placed.len() * 2);
        let mut at = 0;
        let mut events = placed.into_iter().peekable();
        while let Some(first) = events.next() {
            let (start, mut end) = (first.0, first.1);
            let mut lanes: Vec<Vec<(i64, i64, &AgendaItem)>> = vec![vec![first]];
            while let Some(next) = events.next_if(|e| e.0 < end) {
                end = end.max(next.1);
                match lanes
                    .iter_mut()
                    .find(|lane| lane.last().is_none_or(|last| last.1 <= next.0))
                {
                    Some(lane) => lane.push(next),
                    None => lanes.push(vec![next]),
                }
            }
            let mut group = widget::row::with_capacity(lanes.len()).spacing(2);
            for lane in lanes {
                let mut lane_column = widget::column::with_capacity(lane.len() * 2);
                let mut lane_at = start;
                for (from, to, item) in lane {
                    lane_column = lane_column
                        .push(widget::space::vertical().height(Length::Fixed(px(from - lane_at))))
                        .push(self.event_block(item, px(to - from)));
                    lane_at = to;
                }
                group = group.push(lane_column.width(Length::FillPortion(1)));
            }
            column = column
                .push(widget::space::vertical().height(Length::Fixed(px(start - at))))
                .push(group.height(Length::Fixed(px(end - start))));
            at = end;
        }
        column.width(Length::Fill).padding([0, 2]).into()
    }

    fn event_block<'a>(&'a self, item: &'a AgendaItem, height: f32) -> Element<'a, Message> {
        let color = self.calendar_color(&item.calendar);
        let (start, end) = item.span();
        let time = format!(
            "{} – {}",
            start.with_timezone(&Local).format("%H:%M"),
            end.with_timezone(&Local).format("%H:%M")
        );
        let mut text = widget::column::with_capacity(3)
            .push(widget::text::caption_heading(title_of(item)))
            .push(widget::text::caption(time));
        if let Some(place) = &item.location {
            text = text.push(widget::text::caption(place.clone()));
        }
        let block = widget::container(text)
            .padding([2, 4])
            .width(Length::Fill)
            .height(Length::Fixed(height - 1.0))
            .clip(true)
            .class(cosmic::theme::Container::custom(move |theme| {
                let base: Color = theme.cosmic().bg_color().into();
                cosmic::iced::widget::container::Style {
                    background: Some(mix(color, base, 0.75).into()),
                    border: cosmic::iced::Border {
                        radius: 4.0.into(),
                        width: 1.0,
                        color,
                    },
                    ..Default::default()
                }
            }));
        // Events that can be changed are dragged to another time; a
        // press without a move opens them.
        if self.can_edit(item) {
            return widget::mouse_area(block)
                .interaction(cosmic::iced::mouse::Interaction::Grab)
                .on_press(Message::Calendar(CalMsg::DragStart(Box::new(item.clone()))))
                .into();
        }
        widget::button::custom(block)
            .class(cosmic::theme::Button::Text)
            .padding(0)
            .width(Length::Fill)
            .on_press(Message::Calendar(CalMsg::Open(Box::new(item.clone()))))
            .into()
    }

    /// Beside the calendar: the month to pick a day in, and the calendars
    /// to show or hide.
    fn calendar_sidebar(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let anchor = self.anchor();
        let mini = month_picker(
            anchor,
            anchor,
            self.week_start(),
            |day| Message::Calendar(CalMsg::Pick(day)),
            |month| Message::Calendar(CalMsg::Pick(month)),
        );
        let mut list = widget::column::with_capacity(self.calendar.calendars.len() + 4)
            .spacing(spacing.space_xxs)
            .push(widget::text::heading(fl!("calendars")));
        if self.calendar.calendars.is_empty() {
            list = list.push(widget::text::caption(fl!("agenda-loading")));
        }
        let several_accounts = self.accounts.len() > 1;
        for account in &self.accounts {
            let mine: Vec<&AccountCalendar> = self
                .calendar
                .calendars
                .iter()
                .filter(|c| c.account == account.id)
                .collect();
            if mine.is_empty() {
                continue;
            }
            if several_accounts {
                list = list.push(widget::text::caption(account.config.email.clone()));
            }
            for calendar in mine {
                let shown = !self.settings.hidden_calendars.contains(&calendar.id);
                let id = calendar.id.clone();
                list = list.push(
                    widget::row::with_capacity(3)
                        .spacing(spacing.space_xs)
                        .align_y(Alignment::Center)
                        .push(
                            widget::checkbox(shown)
                                .on_toggle(move |_| Message::Calendar(CalMsg::Toggle(id.clone()))),
                        )
                        .push(dot(self.calendar_color(&calendar.id), 10.0))
                        .push(widget::text::body(calendar.name.clone())),
                );
            }
        }
        widget::scrollable(
            widget::column::with_capacity(3)
                .spacing(spacing.space_l)
                .padding(spacing.space_s)
                .push(mini)
                .push(list),
        )
        .into()
    }

    /// The side panel for an event: when, where, which calendar, notes.
    pub(super) fn event_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let Some(item) = &self.calendar.selected else {
            return widget::text::body("").into();
        };
        let (start, end) = item.span();
        let (start, end) = (start.with_timezone(&Local), end.with_timezone(&Local));
        let when = if item.all_day() {
            // The end of a whole-day event is the day after its last.
            let last = (end - Duration::days(1))
                .date_naive()
                .max(start.date_naive());
            if last == start.date_naive() {
                start.format("%A, %B %-d, %Y").to_string()
            } else {
                format!(
                    "{} – {}",
                    start.format("%A, %B %-d"),
                    last.format("%A, %B %-d, %Y")
                )
            }
        } else if start.date_naive() == end.date_naive() {
            format!(
                "{}, {} – {}",
                start.format("%A, %B %-d, %Y"),
                start.format("%H:%M"),
                end.format("%H:%M")
            )
        } else {
            format!(
                "{} – {}",
                start.format("%A, %B %-d, %H:%M"),
                end.format("%A, %B %-d, %Y, %H:%M")
            )
        };
        let mut column = widget::column::with_capacity(8)
            .spacing(spacing.space_s)
            .push(widget::text::title3(title_of(item)))
            .push(widget::text::body(when));
        if let Some(calendar) = self
            .calendar
            .calendars
            .iter()
            .find(|c| c.id == item.calendar)
        {
            let mut label = calendar.name.clone();
            if self.accounts.len() > 1
                && let Some(account) = self.accounts.iter().find(|a| a.id == item.account)
            {
                label = format!("{label} · {}", account.config.email);
            }
            column = column.push(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .align_y(Alignment::Center)
                    .push(dot(self.calendar_color(&item.calendar), 10.0))
                    .push(widget::text::body(label)),
            );
        }
        if let Some(place) = item.location.as_ref().filter(|p| !p.trim().is_empty()) {
            column = column.push(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(icon::from_name("mark-location-symbolic").size(16))
                    .push(widget::text::body(place.clone())),
            );
        }
        if let Some(link) = &item.meeting {
            column = column.push(
                widget::button::suggested(fl!("meeting-join"))
                    .leading_icon(icon::from_name("camera-web-symbolic"))
                    .on_press(Message::OpenLink(link.clone())),
            );
        }
        if let Some(organizer) = &item.organizer {
            column = column.push(widget::text::body(fl!(
                "invite-organizer",
                name = organizer.display().into_owned()
            )));
        }
        if !item.attendees.is_empty() {
            let mut people = widget::column::with_capacity(item.attendees.len() + 1)
                .spacing(spacing.space_xxxs)
                .push(widget::text::heading(fl!(
                    "event-guests",
                    count = item.attendees.len()
                )));
            for attendee in &item.attendees {
                let (icon_name, answer) = match attendee.status {
                    PartStat::Accepted => ("object-select-symbolic", fl!("guest-yes")),
                    PartStat::Declined => ("window-close-symbolic", fl!("guest-no")),
                    PartStat::Tentative => ("dialog-question-symbolic", fl!("guest-maybe")),
                    PartStat::NeedsAction => ("content-loading-symbolic", fl!("guest-waiting")),
                };
                people = people.push(
                    widget::row::with_capacity(2)
                        .spacing(spacing.space_xs)
                        .align_y(Alignment::Center)
                        .push(widget::tooltip(
                            icon::from_name(icon_name).size(16),
                            widget::text::caption(answer),
                            widget::tooltip::Position::Left,
                        ))
                        .push(widget::text::body(attendee.address.display().into_owned())),
                );
            }
            column = column.push(people);
        }
        if !self.calendar.notes.is_empty() {
            column = column
                .push(widget::divider::horizontal::default())
                .push(crate::pages::document_view::view(&self.calendar.notes));
        }
        if self.can_edit(item) {
            column = column
                .push(widget::divider::horizontal::default())
                .push(self.event_actions(item));
        }
        widget::scrollable(column).into()
    }

    /// Edit and Delete, and asking before deleting (which occurrences,
    /// for a recurring event).
    fn event_actions<'a>(&'a self, item: &'a AgendaItem) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let busy = self.calendar.deleting;
        let mut column = widget::column::with_capacity(3).spacing(spacing.space_xs);
        if self.calendar.confirm_delete {
            let delete = |label: String, scope: Scope| {
                widget::button::destructive(label)
                    .on_press_maybe((!busy).then_some(Message::Calendar(CalMsg::Delete(scope))))
            };
            let mut buttons = widget::row::with_capacity(3).spacing(spacing.space_xs);
            if item.recurrence.is_some() {
                buttons = buttons
                    .push(delete(fl!("event-delete-one"), Scope::One))
                    .push(delete(fl!("event-delete-all"), Scope::All));
            } else {
                buttons = buttons.push(delete(fl!("event-delete"), Scope::All));
            }
            buttons = buttons.push(
                widget::button::standard(fl!("cancel"))
                    .on_press(Message::Calendar(CalMsg::AskDelete(false))),
            );
            column = column
                .push(widget::text::body(fl!("event-delete-ask")))
                .push(buttons);
        } else {
            column = column.push(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(
                        widget::button::standard(fl!("event-edit"))
                            .on_press(Message::Calendar(CalMsg::Edit(Box::new(item.clone())))),
                    )
                    .push(
                        widget::button::standard(fl!("event-delete"))
                            .leading_icon(icon::from_name("user-trash-symbolic"))
                            .on_press(Message::Calendar(CalMsg::AskDelete(true))),
                    ),
            );
        }
        if let Some(error) = &self.calendar.delete_error {
            column =
                column.push(widget::text::body(error.clone()).class(cosmic::theme::Text::Accent));
        }
        column.into()
    }
}

/// A month to pick a day in: `shown` is the month on show, `selected`
/// the day picked; `on_month` gets a day of the month moved to.
pub(crate) fn month_picker<'a>(
    shown: NaiveDate,
    selected: NaiveDate,
    week_start: Weekday,
    on_pick: impl Fn(NaiveDate) -> Message,
    on_month: impl Fn(NaiveDate) -> Message,
) -> Element<'a, Message> {
    let today = Local::now().date_naive();
    let days = month_grid(shown, week_start);
    let mut mini = widget::column::with_capacity(8).spacing(2).push(
        widget::row::with_capacity(3)
            .align_y(Alignment::Center)
            .push(widget::text::heading(shown.format("%B %Y").to_string()))
            .push(widget::space::horizontal())
            .push(
                widget::button::icon(icon::from_name("go-previous-symbolic"))
                    .on_press(on_month(add_months(shown, -1))),
            )
            .push(
                widget::button::icon(icon::from_name("go-next-symbolic"))
                    .on_press(on_month(add_months(shown, 1))),
            ),
    );
    let mut names = widget::row::with_capacity(7);
    for day in days.iter().take(7) {
        names = names.push(
            widget::container(widget::text::caption(
                day.format("%a")
                    .to_string()
                    .chars()
                    .take(2)
                    .collect::<String>(),
            ))
            .center_x(Length::FillPortion(1)),
        );
    }
    mini = mini.push(names);
    for week in days.chunks(7) {
        let mut row = widget::row::with_capacity(7);
        for &day in week {
            let label = widget::text::caption(day.format("%-d").to_string());
            let label: Element<'_, Message> = if day.month() == shown.month() {
                label.into()
            } else {
                label
                    .class(cosmic::theme::Text::Custom(|theme| {
                        cosmic::iced::widget::text::Style {
                            color: Some(theme.cosmic().palette.neutral_6.into()),
                            ..Default::default()
                        }
                    }))
                    .into()
            };
            let class = if day == selected {
                cosmic::theme::Button::Suggested
            } else if day == today {
                cosmic::theme::Button::Standard
            } else {
                cosmic::theme::Button::Text
            };
            row = row.push(
                widget::button::custom(widget::container(label).center_x(Length::Fill))
                    .class(class)
                    .padding([2, 0])
                    .width(Length::FillPortion(1))
                    .on_press(on_pick(day)),
            );
        }
        mini = mini.push(row);
    }
    mini.into()
}

/// The scroll area of the week's hours, to start it at the morning.
pub(super) fn week_scroll_id() -> widget::Id {
    widget::Id::new("calendar-week-hours")
}

/// The same occurrence of the same event.
fn same_occurrence(a: &AgendaItem, b: &AgendaItem) -> bool {
    a.uid == b.uid && a.calendar == b.calendar && a.recurrence == b.recurrence && a.start == b.start
}

/// `item` moved by `delta`.
fn moved(item: &AgendaItem, delta: Duration) -> AgendaItem {
    use mail_core::calendar::When;
    let shift = |w: &When| match w {
        When::Day(d) => When::Day(*d + Duration::days(delta.num_days())),
        other => When::At(mail_core::calendar::instant(other) + delta),
    };
    AgendaItem {
        start: shift(&item.start),
        end: item.end.as_ref().map(shift),
        ..item.clone()
    }
}

fn title_of(item: &AgendaItem) -> String {
    if item.summary.trim().is_empty() {
        fl!("invite-untitled")
    } else {
        item.summary.clone()
    }
}

fn dot<'a>(color: Color, size: f32) -> Element<'a, Message> {
    widget::container(widget::space::horizontal().width(Length::Fixed(size)))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .class(cosmic::theme::Container::custom(move |_| {
            cosmic::iced::widget::container::Style {
                background: Some(color.into()),
                border: cosmic::iced::Border {
                    radius: (size / 2.0).into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }))
        .into()
}

/// `a` mixed with `b`, `amount` of the way to `b`.
fn mix(a: Color, b: Color, amount: f32) -> Color {
    let m = |x: f32, y: f32| x + (y - x) * amount;
    Color::from_rgb(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b))
}

/// Black or white, whichever reads better on `color`.
fn on_color(color: Color) -> Color {
    let luminance = 0.299 * color.r + 0.587 * color.g + 0.114 * color.b;
    if luminance > 0.6 {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

fn local_midnight(day: NaiveDate) -> chrono::DateTime<chrono::Utc> {
    Local
        .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap_or_default())
        .earliest()
        .map_or_else(chrono::Utc::now, |t| t.with_timezone(&chrono::Utc))
}

fn first_of_month(day: NaiveDate) -> NaiveDate {
    day.with_day(1).unwrap_or(day)
}

/// `day` moved by `n` months, kept within the shorter months.
fn add_months(day: NaiveDate, n: i32) -> NaiveDate {
    let months = day.year() * 12 + day.month0() as i32 + n;
    let (year, month) = (months.div_euclid(12), months.rem_euclid(12) as u32 + 1);
    (1..=day.day())
        .rev()
        .find_map(|d| NaiveDate::from_ymd_opt(year, month, d))
        .unwrap_or(day)
}

/// The seven days of `day`'s week.
fn week_of(day: NaiveDate, start: Weekday) -> Vec<NaiveDate> {
    let back = (7 + day.weekday().num_days_from_monday() - start.num_days_from_monday()) % 7;
    let first = day - Duration::days(back.into());
    (0..7).map(|n| first + Duration::days(n)).collect()
}

/// The number of the week `days` are in (ISO 8601: week 1 has the year's
/// first Thursday). Given a whole week, its Thursday decides, so a week
/// from Sunday has the number of the Monday after.
fn week_number(days: &[NaiveDate]) -> Option<u32> {
    days.iter()
        .find(|d| d.weekday() == Weekday::Thu)
        .or(days.first())
        .map(|d| d.iso_week().week())
}

/// A week's number, beside its days.
fn week_label<'a>(days: &[NaiveDate]) -> Element<'a, Message> {
    let number = week_number(days).map(|n| n.to_string()).unwrap_or_default();
    widget::text::caption_heading(number).class(muted()).into()
}

/// The six weeks the month view shows for `day`'s month.
fn month_grid(day: NaiveDate, start: Weekday) -> Vec<NaiveDate> {
    let first = week_of(first_of_month(day), start)[0];
    (0..42).map(|n| first + Duration::days(n)).collect()
}

/// The weeks of `day`'s month alone, for the month view: four to six.
fn month_weeks(day: NaiveDate, start: Weekday) -> Vec<NaiveDate> {
    let mut days = month_grid(day, start);
    let end = add_months(first_of_month(day), 1);
    while days.len() > 7 && days[days.len() - 7] >= end {
        days.truncate(days.len() - 7);
    }
    days
}

/// Rows for events in a week of the month `height` tall, under its dates.
/// Never less than two: an event, and how many more there are.
fn event_rows(height: f32) -> usize {
    let room = height - 1.0 - 4.0 - DATE_HEIGHT;
    ((room / (BAR_HEIGHT + EVENT_GAP)) as usize).max(2)
}

/// What one day of the month shows of its events at a time.
#[derive(Debug, Default, PartialEq)]
struct Place {
    /// The rows its first events take.
    rows: Vec<usize>,
    /// How many events, whole-day ones included, have no room; said in
    /// the last row.
    more: usize,
}

/// Fits a week's events in `rows` rows: which bars are drawn, and where
/// each day's `timed` events go. A day with too many keeps its last row
/// to say how many more, and a row for an event at a time if it has one,
/// so that people off that day do not hide a meeting.
fn fit(bars: &[Bar<'_>], timed: &[usize], rows: usize) -> (Vec<bool>, Vec<Place>) {
    let mut shown: Vec<bool> = bars.iter().map(|b| b.lane < rows).collect();
    let mut full = vec![false; timed.len()];
    let covers = |b: &Bar<'_>, col: usize| (b.first..=b.last).contains(&col);
    // Hiding a bar fills up its other days too, which may hide more.
    loop {
        for (col, full) in full.iter_mut().enumerate() {
            let (drawn, hidden): (Vec<_>, Vec<_>) = bars
                .iter()
                .zip(&shown)
                .filter(|(b, _)| covers(b, col))
                .partition(|(_, shown)| **shown);
            *full |= !hidden.is_empty() || drawn.len() + timed[col] > rows;
        }
        let mut changed = false;
        for (bar, shown) in bars.iter().zip(&mut shown) {
            let fits = (bar.first..=bar.last).all(|col| {
                let kept = if !full[col] {
                    0
                } else if timed[col] == 0 {
                    1
                } else {
                    2
                };
                bar.lane + kept < rows
            });
            if *shown && !fits {
                *shown = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let places = (0..timed.len())
        .map(|col| {
            let here = || bars.iter().zip(&shown).filter(|(b, _)| covers(b, col));
            let last = if full[col] { rows - 1 } else { rows };
            let free: Vec<usize> = (0..last)
                .filter(|row| !here().any(|(b, shown)| *shown && b.lane == *row))
                .take(timed[col])
                .collect();
            Place {
                more: here().filter(|(_, shown)| !**shown).count() + timed[col] - free.len(),
                rows: free,
            }
        })
        .collect();
    (shown, places)
}

/// Something drawn from one column of a week to another.
type Span<'a> = (usize, usize, Element<'a, Message>);

/// A row of a week `width` days long: each span across its days, with
/// empty room between.
fn span_row(mut spans: Vec<Span<'_>>, width: usize) -> Element<'_, Message> {
    spans.sort_by_key(|s| s.0);
    let gap = |days: usize| widget::Space::new().width(Length::FillPortion(days as u16));
    let mut row = widget::row::with_capacity(2 * spans.len() + 1);
    let mut col = 0;
    for (first, last, content) in spans {
        if first > col {
            row = row.push(gap(first - col));
        }
        row = row.push(
            widget::container(content)
                .padding([0, 3])
                .width(Length::FillPortion((last - first + 1) as u16)),
        );
        col = last + 1;
    }
    if col < width {
        row = row.push(gap(width - col));
    }
    row.height(Length::Fixed(BAR_HEIGHT)).into()
}

/// Whether an event has ended.
fn is_over(item: &AgendaItem, now: chrono::DateTime<chrono::Utc>) -> bool {
    item.span().1 <= now
}

/// An event's colour once it is over.
fn faded(color: Color) -> Color {
    Color { a: FADED, ..color }
}

/// A thin line between the month's days or weeks.
fn line<'a>(width: Length, height: Length) -> Element<'a, Message> {
    widget::container(widget::Space::new())
        .width(width)
        .height(height)
        .class(cosmic::theme::Container::custom(|theme| {
            cosmic::iced::widget::container::Style {
                background: Some(Color::from(theme.cosmic().bg_divider()).into()),
                ..Default::default()
            }
        }))
        .into()
}

/// The card the month is drawn on.
fn month_card() -> cosmic::theme::Container<'static> {
    cosmic::theme::Container::custom(|theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        cosmic::iced::widget::container::Style {
            background: Some(Color::from(cosmic.bg_component_color()).into()),
            border: cosmic::iced::Border {
                radius: cosmic.corner_radii.radius_m.into(),
                width: 1.0,
                color: cosmic.bg_divider().into(),
            },
            ..Default::default()
        }
    })
}

/// Where the week view's hours start: an hour before the first event of
/// the week, or 07:00.
pub(super) fn morning_offset(items: &[AgendaItem], days: &[NaiveDate]) -> f32 {
    let first = items
        .iter()
        .filter(|i| !i.all_day())
        .map(|i| i.span().0.with_timezone(&Local))
        .filter(|t| days.contains(&t.date_naive()))
        .map(|t| t.hour())
        .min()
        .unwrap_or(8);
    first.saturating_sub(1).min(7) as f32 * HOUR
}

/// Behind a day's number in the week and day views: filled with the
/// accent for today, nothing for other days.
fn today_pill(today: bool) -> cosmic::theme::Container<'static> {
    cosmic::theme::Container::custom(move |theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        if !today {
            return cosmic::iced::widget::container::Style::default();
        }
        cosmic::iced::widget::container::Style {
            background: Some(cosmic::iced::Color::from(cosmic.accent.base).into()),
            text_color: Some(cosmic.accent.on.into()),
            border: cosmic::iced::Border {
                radius: 12.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
}

/// An event drawn as a bar across the days it covers in a week.
struct Bar<'a> {
    item: &'a AgendaItem,
    /// Its first and last column in the week.
    first: usize,
    last: usize,
    /// Which row of bars it is in, from the top.
    lane: usize,
    /// It began before the week, or goes on after it.
    before: bool,
    after: bool,
}

/// The events `as_bar` picks that fall in `week`, as bars in lanes: each
/// in the topmost lane free for all its days, the earliest and then the
/// longest placed first, so long ones stay on top as calendars show them.
fn week_bars<'a>(
    items: &[&'a AgendaItem],
    week: &[NaiveDate],
    as_bar: impl Fn(&AgendaItem) -> bool,
) -> Vec<Bar<'a>> {
    let (Some(&start), Some(&end)) = (week.first(), week.last()) else {
        return Vec::new();
    };
    let edges = [
        start - chrono::Duration::days(1),
        end + chrono::Duration::days(1),
    ];
    let mut bars: Vec<Bar<'a>> = items
        .iter()
        .copied()
        .filter(|i| as_bar(i))
        .filter_map(|item| {
            let days = mail_core::caldav::days_of(item, week);
            let cols = days.iter().filter_map(|d| week.iter().position(|w| w == d));
            let (first, last) = cols.fold(None, |range: Option<(usize, usize)>, c| {
                Some(range.map_or((c, c), |(a, b)| (a.min(c), b.max(c))))
            })?;
            let beyond = mail_core::caldav::days_of(item, &edges);
            Some(Bar {
                item,
                first,
                last,
                lane: 0,
                before: first == 0 && beyond.contains(&edges[0]),
                after: last == week.len() - 1 && beyond.contains(&edges[1]),
            })
        })
        .collect();
    bars.sort_by_key(|b| (b.first, std::cmp::Reverse(b.last - b.first)));
    // The last column used in each lane so far.
    let mut lanes: Vec<usize> = Vec::new();
    for bar in &mut bars {
        bar.lane = match lanes.iter().position(|&end| end < bar.first) {
            Some(lane) => lane,
            None => {
                lanes.push(0);
                lanes.len() - 1
            }
        };
        lanes[bar.lane] = bar.last;
    }
    bars
}

/// A timed event that runs past midnight into another day.
fn many_days(item: &AgendaItem) -> bool {
    let (start, end) = item.span();
    let (start, end) = (start.with_timezone(&Local), end.with_timezone(&Local));
    (end - chrono::Duration::seconds(1)).date_naive() > start.date_naive()
}

/// The frame of the Month, Week and Day control: a rounded trough.
fn segments() -> cosmic::theme::Container<'static> {
    cosmic::theme::Container::custom(|theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(theme.transparent).component;
        cosmic::iced::widget::container::Style {
            background: Some(cosmic::iced::Color::from(component.base).into()),
            border: cosmic::iced::Border {
                radius: cosmic.corner_radii.radius_xl.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
}

/// One of Month, Week and Day: the chosen one filled with the accent,
/// the others plain until hovered.
fn segment(on: bool) -> cosmic::theme::Button {
    let style = move |hovered: bool, theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(theme.transparent).component;
        let mut s = cosmic::widget::button::Style::new();
        s.border_radius = cosmic.corner_radii.radius_xl.into();
        if on {
            s.background = Some(cosmic::iced::Color::from(cosmic.accent.base).into());
            s.text_color = Some(cosmic.accent.on.into());
        } else {
            s.text_color = Some(component.on.into());
            if hovered {
                s.background = Some(cosmic::iced::Color::from(component.hover).into());
            }
        }
        s
    };
    cosmic::theme::Button::Custom {
        active: Box::new(move |_, t| style(false, t)),
        disabled: Box::new(move |t| style(false, t)),
        hovered: Box::new(move |_, t| style(true, t)),
        pressed: Box::new(move |_, t| style(true, t)),
    }
}

/// The text colour on the calendar, `alpha` strong.
fn text_color(theme: &cosmic::Theme, alpha: f32) -> Color {
    let on = theme.cosmic().background(theme.transparent).component.on;
    Color {
        a: alpha,
        ..on.into()
    }
}

/// Text a step quieter than the body: day names, week numbers, other
/// months' dates and events that are over.
fn muted() -> cosmic::theme::Text {
    cosmic::theme::Text::Custom(|theme| cosmic::iced::widget::text::Style {
        color: Some(text_color(theme, 0.6)),
        ..Default::default()
    })
}

/// The body's text colour, also inside a button.
fn plain() -> cosmic::theme::Text {
    cosmic::theme::Text::Custom(|theme| cosmic::iced::widget::text::Style {
        color: Some(text_color(theme, 1.0)),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weeks_and_months() {
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        // Wednesday 9 December 2026.
        assert_eq!(week_of(d(2026, 12, 9), Weekday::Mon)[0], d(2026, 12, 7));
        assert_eq!(week_of(d(2026, 12, 9), Weekday::Sun)[0], d(2026, 12, 6));
        assert_eq!(week_of(d(2026, 12, 6), Weekday::Mon)[0], d(2026, 11, 30));
        let grid = month_grid(d(2026, 12, 20), Weekday::Mon);
        assert_eq!((grid[0], grid.len()), (d(2026, 11, 30), 42));
        assert_eq!(add_months(d(2026, 1, 31), 1), d(2026, 2, 28));
        assert_eq!(add_months(d(2026, 1, 15), -1), d(2025, 12, 15));
        assert_eq!(add_months(d(2026, 12, 1), 1), d(2027, 1, 1));
    }

    #[test]
    fn week_numbers() {
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let numbers = |start| -> Vec<u32> {
            month_grid(d(2026, 12, 17), start)
                .chunks(7)
                .filter_map(week_number)
                .collect()
        };
        assert_eq!(numbers(Weekday::Mon), [49, 50, 51, 52, 53, 1]);
        assert_eq!(numbers(Weekday::Sun), [49, 50, 51, 52, 53, 1]);
        // A day alone has its own week's.
        assert_eq!(week_number(&[d(2027, 1, 3)]), Some(53));
        assert_eq!(week_number(&[d(2027, 1, 4)]), Some(1));
    }

    fn whole_days(summary: &str, from: NaiveDate, days: i64) -> AgendaItem {
        use mail_core::calendar::When;
        AgendaItem {
            account: 1,
            calendar: String::new(),
            uid: summary.into(),
            summary: summary.into(),
            location: None,
            description: None,
            start: When::Day(from),
            end: Some(When::Day(from + chrono::Duration::days(days))),
            recurrence: None,
            rrule: None,
            alarms: Vec::new(),
            meeting: None,
            organizer: None,
            attendees: Vec::new(),
        }
    }

    #[test]
    fn the_month_shows_only_its_weeks() {
        let weeks =
            |y, m, start| month_weeks(NaiveDate::from_ymd_opt(y, m, 17).unwrap(), start).len() / 7;
        assert_eq!(weeks(2026, 12, Weekday::Mon), 5);
        assert_eq!(weeks(2026, 8, Weekday::Mon), 6);
        // February 2027 begins on a Monday.
        assert_eq!(weeks(2027, 2, Weekday::Mon), 4);
        assert_eq!(weeks(2027, 2, Weekday::Sun), 5);
    }

    #[test]
    fn events_fit_the_rows_there_are() {
        let d = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
        let week = week_of(d(17), Weekday::Mon);
        // Three people off on Thursday, one of them until Friday.
        let off = [
            whole_days("Ada off", d(17), 2),
            whole_days("Bob off", d(17), 1),
            whole_days("Cy off", d(17), 1),
        ];
        let off: Vec<&AgendaItem> = off.iter().collect();
        let bars = week_bars(&off, &week, |_| true);
        let place = |rows: &[usize], more| Place {
            rows: rows.to_vec(),
            more,
        };
        let timed = [0, 1, 0, 1, 1, 0, 0];

        // Room for all: the meeting goes under the bars, or beside them.
        let (shown, days) = fit(&bars, &timed, 4);
        assert_eq!(shown, [true; 3]);
        assert_eq!(days[1], place(&[0], 0));
        assert_eq!(days[3], place(&[3], 0));
        assert_eq!(days[4], place(&[1], 0));

        // One row short: the meeting still shows, and "+2 more".
        let (shown, days) = fit(&bars, &timed, 3);
        assert_eq!(shown, [true, false, false]);
        assert_eq!(days[3], place(&[1], 2));
        assert_eq!(days[4], place(&[1], 0));

        // Hiding the long bar counts on its other day too.
        let (shown, days) = fit(&bars, &timed, 2);
        assert_eq!(shown, [false; 3]);
        assert_eq!(days[3], place(&[0], 3));
        assert_eq!(days[4], place(&[0], 1));

        // Many meetings and nothing else.
        let (_, days) = fit(&[], &[5], 3);
        assert_eq!(days[0], place(&[0, 1], 3));
    }

    #[test]
    fn many_day_events_are_one_bar_in_lanes() {
        let d = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        // The week of Monday 28 December.
        let week = week_of(d(12, 28), Weekday::Mon);
        // Away from the 24th to 4 January: across the whole week, and
        // beyond it on both sides.
        let away = whole_days("Away", d(12, 24), 12);
        // Tuesday and Wednesday, then Wednesday alone, then Friday.
        let trip = whole_days("Trip", d(12, 29), 2);
        let call = whole_days("Call", d(12, 30), 1);
        let party = whole_days("Party", d(11, 2), 1);
        let fri = whole_days("Fri", NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(), 1);
        let items = [&call, &trip, &away, &party, &fri];
        let bars = week_bars(&items, &week, |_| true);
        let find = |name: &str| bars.iter().find(|b| b.item.summary == name).unwrap();

        let away = find("Away");
        assert_eq!((away.first, away.last, away.lane), (0, 6, 0));
        assert!(away.before && away.after);
        let trip = find("Trip");
        assert_eq!((trip.first, trip.last, trip.lane), (1, 2, 1));
        assert!(!trip.before && !trip.after);
        // Wednesday is taken in lane 1, so the call goes below.
        assert_eq!(find("Call").lane, 2);
        // Friday is free again in lane 1.
        assert_eq!((find("Fri").first, find("Fri").lane), (4, 1));
        // Nothing of it in this week.
        assert!(bars.iter().all(|b| b.item.summary != "Party"));
    }
}
