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
}

/// Height of an hour in the week view.
const HOUR: f32 = 48.0;
/// Events shown in a month's day before "+n more".
const PER_DAY: usize = 3;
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
    fn week_start(&self) -> Weekday {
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
        // The agenda is the calendar's own summary: not both at once.
        if self.drawer == Some(Drawer::Agenda) {
            self.drawer = None;
            self.core.set_show_context(false);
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
            CalMsg::Open(item) => {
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
        if self.calendar.view != CalView::Week {
            return Task::none();
        }
        let anchor = self.anchor();
        let days = week_of(anchor, self.week_start());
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
        if !self.core.is_condensed() {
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
        };
        let view_button = |label: String, view: CalView| {
            if self.calendar.view == view {
                widget::button::suggested(label).on_press(Message::Calendar(CalMsg::View(view)))
            } else {
                widget::button::standard(label).on_press(Message::Calendar(CalMsg::View(view)))
            }
        };
        let loading = self
            .calendar
            .loading
            .contains(&(anchor.year(), anchor.month()));
        let toolbar = widget::row::with_capacity(9)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(
                widget::button::standard(fl!("calendar-today"))
                    .on_press(Message::Calendar(CalMsg::Today)),
            )
            .push(
                widget::button::icon(icon::from_name("go-previous-symbolic"))
                    .tooltip(fl!("calendar-previous"))
                    .on_press(Message::Calendar(CalMsg::Step(-1))),
            )
            .push(
                widget::button::icon(icon::from_name("go-next-symbolic"))
                    .tooltip(fl!("calendar-next"))
                    .on_press(Message::Calendar(CalMsg::Step(1))),
            )
            .push(widget::text::title4(title))
            .push(widget::space::horizontal())
            .push_maybe(loading.then(|| widget::text::caption(fl!("agenda-loading"))))
            .push(view_button(fl!("calendar-month"), CalView::Month))
            .push(view_button(fl!("calendar-week"), CalView::Week))
            .push(
                widget::button::icon(icon::from_name("view-refresh-symbolic"))
                    .tooltip(fl!("agenda-refresh"))
                    .on_press_maybe((!loading).then_some(Message::Calendar(CalMsg::Refresh))),
            );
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
                    CalView::Week => self.week_view(&items),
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
                widget::container(widget::text::caption_heading(day.format("%a").to_string()))
                    .center_x(Length::FillPortion(1)),
            );
        }
        row.into()
    }

    fn month_view<'a>(&'a self, items: &[&'a AgendaItem]) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let anchor = self.anchor();
        let today = Local::now().date_naive();
        let days = month_grid(anchor, self.week_start());
        let mut grid = widget::column::with_capacity(7)
            .spacing(1)
            .push(self.weekday_headings(&days));
        for week in days.chunks(7) {
            let mut row = widget::row::with_capacity(7).spacing(1);
            for &day in week {
                let on_day: Vec<&AgendaItem> = items
                    .iter()
                    .copied()
                    .filter(|i| mail_core::caldav::days_of(i, &[day]).contains(&day))
                    .collect();
                let number = widget::button::text(day.format("%-d").to_string())
                    .class(if day == today {
                        cosmic::theme::Button::Suggested
                    } else {
                        cosmic::theme::Button::Text
                    })
                    .padding([0, spacing.space_xxs])
                    .on_press(Message::Calendar(CalMsg::OpenDay(day)));
                let mut cell = widget::column::with_capacity(PER_DAY + 2)
                    .spacing(2)
                    .push(number);
                for item in on_day.iter().take(PER_DAY) {
                    cell = cell.push(self.event_chip(item, day));
                }
                if on_day.len() > PER_DAY {
                    let more = on_day.len() - PER_DAY;
                    cell = cell.push(
                        widget::button::text(fl!("calendar-more", count = more))
                            .padding([0, spacing.space_xxs])
                            .on_press(Message::Calendar(CalMsg::OpenDay(day))),
                    );
                }
                let other_month = day.month() != anchor.month();
                row = row.push(
                    widget::container(cell)
                        .padding(spacing.space_xxxs)
                        .width(Length::FillPortion(1))
                        .height(Length::Fill)
                        .class(cosmic::theme::Container::custom(move |theme| {
                            let cosmic = theme.cosmic();
                            let bg: Color = if other_month {
                                Color::TRANSPARENT
                            } else {
                                cosmic.bg_component_color().into()
                            };
                            cosmic::iced::widget::container::Style {
                                background: Some(bg.into()),
                                border: cosmic::iced::Border {
                                    radius: 4.0.into(),
                                    width: 0.0,
                                    color: Color::TRANSPARENT,
                                },
                                ..Default::default()
                            }
                        })),
                );
            }
            grid = grid.push(row.height(Length::FillPortion(1)));
        }
        grid.into()
    }

    /// An event in a month's day: a coloured bar for whole days, the time
    /// and a coloured dot otherwise.
    fn event_chip<'a>(&'a self, item: &'a AgendaItem, day: NaiveDate) -> Element<'a, Message> {
        let color = self.calendar_color(&item.calendar);
        let title = title_of(item);
        let content: Element<'_, Message> = if item.all_day() {
            widget::container(
                widget::text::caption(title).wrapping(cosmic::iced::widget::text::Wrapping::None),
            )
            .padding([1, 6])
            .width(Length::Fill)
            .class(cosmic::theme::Container::custom(move |_| {
                cosmic::iced::widget::container::Style {
                    background: Some(color.into()),
                    text_color: Some(on_color(color)),
                    border: cosmic::iced::Border {
                        radius: 3.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            }))
            .into()
        } else {
            let (start, _) = item.span();
            let start = start.with_timezone(&Local);
            // An event that began the day before shows from midnight.
            let time = if start.date_naive() < day {
                String::new()
            } else {
                start.format("%H:%M").to_string()
            };
            widget::row::with_capacity(3)
                .spacing(4)
                .align_y(Alignment::Center)
                .push(dot(color, 8.0))
                .push(widget::text::caption(time))
                .push(
                    widget::text::caption(title)
                        .wrapping(cosmic::iced::widget::text::Wrapping::None),
                )
                .into()
        };
        widget::button::custom(content)
            .class(cosmic::theme::Button::Text)
            .padding(0)
            .width(Length::Fill)
            .on_press(Message::Calendar(CalMsg::Open(Box::new(item.clone()))))
            .into()
    }

    fn week_view<'a>(&'a self, items: &[&'a AgendaItem]) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let today = Local::now().date_naive();
        let days = week_of(self.anchor(), self.week_start());
        const GUTTER: f32 = 48.0;

        // Day names, then the whole-day events.
        let mut names = widget::row::with_capacity(8)
            .push(widget::space::horizontal().width(Length::Fixed(GUTTER)));
        let mut all_day = widget::row::with_capacity(8)
            .push(widget::space::horizontal().width(Length::Fixed(GUTTER)));
        for &day in &days {
            let label = day.format("%a %-d").to_string();
            let heading: Element<'_, Message> = if day == today {
                widget::text::heading(label)
                    .class(cosmic::theme::Text::Accent)
                    .into()
            } else {
                widget::text::heading(label).into()
            };
            names = names.push(
                widget::button::custom(heading)
                    .class(cosmic::theme::Button::Text)
                    .on_press(Message::Calendar(CalMsg::Pick(day)))
                    .width(Length::FillPortion(1)),
            );
            let mut column = widget::column::with_capacity(4).spacing(2);
            for item in items
                .iter()
                .filter(|i| i.all_day() && mail_core::caldav::days_of(i, &[day]).contains(&day))
            {
                column = column.push(self.event_chip(item, day));
            }
            all_day = all_day.push(column.width(Length::FillPortion(1)).padding([0, 1]));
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
            let lines = (0..24).fold(widget::column::with_capacity(24), |column, _| {
                column.push(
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
                )
            });
            let timed: Vec<&AgendaItem> = items.iter().copied().filter(|i| !i.all_day()).collect();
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
        widget::button::custom(
            widget::container(text)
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
                })),
        )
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
        let today = Local::now().date_naive();
        let days = month_grid(anchor, self.week_start());
        let mut mini = widget::column::with_capacity(8).spacing(2).push(
            widget::row::with_capacity(3)
                .align_y(Alignment::Center)
                .push(widget::text::heading(anchor.format("%B %Y").to_string()))
                .push(widget::space::horizontal())
                .push(
                    widget::button::icon(icon::from_name("go-previous-symbolic"))
                        .on_press(Message::Calendar(CalMsg::Pick(add_months(anchor, -1)))),
                )
                .push(
                    widget::button::icon(icon::from_name("go-next-symbolic"))
                        .on_press(Message::Calendar(CalMsg::Pick(add_months(anchor, 1)))),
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
                let label: Element<'_, Message> = if day.month() == anchor.month() {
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
                let class = if day == anchor {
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
                        .on_press(Message::Calendar(CalMsg::Pick(day))),
                );
            }
            mini = mini.push(row);
        }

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
                name = organizer.display().to_owned()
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
                        .push(widget::text::body(attendee.address.display().to_owned())),
                );
            }
            column = column.push(people);
        }
        if let Some(notes) = item.description.as_ref().filter(|d| !d.trim().is_empty()) {
            column = column
                .push(widget::divider::horizontal::default())
                .push(widget::text::body(notes.trim().to_owned()));
        }
        column.into()
    }
}

/// The scroll area of the week's hours, to start it at the morning.
pub(super) fn week_scroll_id() -> widget::Id {
    widget::Id::new("calendar-week-hours")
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

/// The six weeks the month view shows for `day`'s month.
fn month_grid(day: NaiveDate, start: Weekday) -> Vec<NaiveDate> {
    let first = week_of(first_of_month(day), start)[0];
    (0..42).map(|n| first + Duration::days(n)).collect()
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
}
