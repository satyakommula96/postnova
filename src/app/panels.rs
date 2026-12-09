// SPDX-License-Identifier: GPL-3.0-only

//! Panes and panels beside the reader: the list heading, the bulk-selection view, the outbox,
//! the agenda and the contacts.

use super::*;

impl App {
    /// The list's title: the folder (or search) and its unread count.
    pub(super) fn list_heading(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let name = if !self.search.trim().is_empty() {
            fl!("search-results")
        } else {
            match self.active {
                Mailbox::Combined(role) => sidebar::role_label(role),
                Mailbox::Folder(id) => self
                    .folders
                    .values()
                    .flatten()
                    .find(|f| f.id == id)
                    .map(sidebar::folder_label)
                    .unwrap_or_default(),
                Mailbox::Starred => fl!("starred"),
                Mailbox::Snoozed => fl!("snoozed"),
            }
        };
        let unread = self.messages.iter().filter(|m| m.unread).count();
        let full_count = fl!("unread-count", count = unread);
        // Measured against the width it gets: when space is short the
        // count shrinks to just the number first, then the name ends in
        // "…" (rather than being cut off mid-letter).
        cosmic::iced::widget::responsive(move |size| {
            // Rough widths of a title3 and a caption_heading letter.
            const TITLE_LETTER: f32 = 12.5;
            const CAPTION_LETTER: f32 = 7.5;
            let gap = f32::from(spacing.space_xs);
            let pill = |text: &str| -> f32 {
                if unread == 0 {
                    0.0
                } else {
                    text.chars().count() as f32 * CAPTION_LETTER + 2.0 * gap + gap
                }
            };
            let name_width = name.chars().count() as f32 * TITLE_LETTER;
            let count = if name_width + pill(&full_count) <= size.width {
                full_count.clone()
            } else {
                unread.to_string()
            };
            let room = (size.width - pill(&count)).max(TITLE_LETTER);
            let shown = sidebar::ellipsize(&name, (room / TITLE_LETTER) as usize);
            let mut row = widget::row::with_capacity(2)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .push(
                    widget::container(
                        widget::text::title3(shown)
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .width(Length::Fill)
                    .clip(true),
                );
            if unread > 0 {
                row = row.push(
                    widget::container(
                        widget::text::caption_heading(count)
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .padding([2, spacing.space_xs])
                    .class(cosmic::theme::Container::custom(|theme| {
                        let accent: cosmic::iced::Color = theme.cosmic().accent.base.into();
                        cosmic::iced::widget::container::Style {
                            background: Some(accent.scale_alpha(0.18).into()),
                            text_color: Some(accent),
                            border: cosmic::iced::Border {
                                radius: 10.0.into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        }
                    })),
                );
            }
            row.into()
        })
        .height(Length::Shrink)
        .into()
    }

    pub(super) fn reload_outbox(&mut self) {
        if let Ok(service) = &self.service {
            self.queued = service.outbox().unwrap_or_default();
        }
        if self.queued.is_empty() && self.drawer == Some(Drawer::Outbox) {
            self.drawer = None;
            self.core.set_show_context(false);
        }
    }

    /// The outbox panel: each waiting message with when it goes out (or
    /// why it has not), and Send now / Edit / Cancel.
    pub(super) fn outbox_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        if self.queued.is_empty() {
            return widget::text::body(fl!("outbox-empty")).into();
        }
        let now = chrono::Utc::now();
        let mut list = widget::column::with_capacity(self.queued.len()).spacing(spacing.space_s);
        for item in &self.queued {
            let m = &item.message;
            let subject = if m.subject.trim().is_empty() {
                fl!("outbox-no-subject")
            } else {
                m.subject.clone()
            };
            let who =
                m.to.iter()
                    .chain(&m.cc)
                    .map(|a| a.display().to_owned())
                    .collect::<Vec<_>>()
                    .join(", ");
            let status = match &item.last_error {
                Some(error) if item.send_at <= now => fl!("outbox-waiting", error = error.clone()),
                _ => fl!(
                    "outbox-sends-at",
                    when = item
                        .send_at
                        .with_timezone(&chrono::Local)
                        .format("%a %b %-d, %H:%M")
                        .to_string()
                ),
            };
            let id = item.id;
            list = list.push(
                widget::container(
                    widget::column::with_capacity(4)
                        .spacing(spacing.space_xxs)
                        .push(widget::text::heading(subject))
                        .push(widget::text::caption(fl!("outbox-to", who = who)))
                        .push(widget::text::body(status))
                        .push(
                            widget::flex_row(vec![
                                widget::button::suggested(fl!("send-now"))
                                    .on_press(Message::OutboxSendNow(id))
                                    .into(),
                                widget::button::standard(fl!("edit"))
                                    .on_press(Message::OutboxEdit(id))
                                    .into(),
                                widget::button::destructive(fl!("cancel"))
                                    .on_press(Message::OutboxCancel(id))
                                    .into(),
                            ])
                            .row_spacing(spacing.space_xxs)
                            .column_spacing(spacing.space_xs),
                        ),
                )
                .padding(spacing.space_s)
                .width(Length::Fill)
                .class(cosmic::theme::Container::Card),
            );
        }
        list.into()
    }

    /// Asks every account's calendars for the coming week.
    pub(super) fn load_agenda(&mut self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        self.agenda = None;
        let days = agenda_days();
        let local_midnight = |day: chrono::NaiveDate| {
            use chrono::TimeZone;
            chrono::Local
                .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap_or_default())
                .earliest()
                .map_or_else(chrono::Utc::now, |t| t.with_timezone(&chrono::Utc))
        };
        let from = local_midnight(days[0]);
        let to = local_midnight(days[days.len() - 1] + chrono::Duration::days(1));
        cosmic::task::future(async move {
            Message::AgendaLoaded(service.agenda(from, to).await.map_err(|e| e.to_string()))
        })
    }

    /// The agenda panel: the coming week's events, day by day.
    pub(super) fn agenda_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let refresh = widget::button::standard(fl!("agenda-refresh"))
            .leading_icon(icon::from_name("view-refresh-symbolic"))
            .on_press_maybe(self.agenda.is_some().then_some(Message::OpenAgenda));
        let open = widget::button::standard(fl!("open-calendar"))
            .leading_icon(icon::from_name("x-office-calendar-symbolic"))
            .on_press(Message::ShowSection(Section::Calendar));
        let mut list = widget::column::with_capacity(16)
            .spacing(spacing.space_s)
            .push(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(refresh)
                    .push(open),
            );
        let items = match &self.agenda {
            None => return list.push(widget::text::body(fl!("agenda-loading"))).into(),
            Some(Err(e)) => {
                return list
                    .push(widget::text::body(fl!("agenda-failed", error = e.clone())))
                    .into();
            }
            Some(Ok(items)) if items.is_empty() => {
                return list.push(widget::text::body(fl!("agenda-empty"))).into();
            }
            Some(Ok(items)) => items,
        };
        let days = agenda_days();
        let several_accounts = self.accounts.len() > 1;
        for (n, day) in days.iter().enumerate() {
            let on_day: Vec<&mail_core::caldav::AgendaItem> = items
                .iter()
                .filter(|i| mail_core::caldav::days_of(i, &days).contains(day))
                .collect();
            if on_day.is_empty() {
                continue;
            }
            let title = match n {
                0 => fl!("agenda-today"),
                1 => fl!("agenda-tomorrow"),
                _ => day.format("%A, %B %-d").to_string(),
            };
            list = list.push(widget::text::heading(title));
            for item in on_day {
                let when = if item.all_day() {
                    fl!("agenda-all-day")
                } else {
                    let (start, end) = item.span();
                    let (start, end) = (
                        start.with_timezone(&chrono::Local),
                        end.with_timezone(&chrono::Local),
                    );
                    if end > start {
                        format!("{} – {}", start.format("%H:%M"), end.format("%H:%M"))
                    } else {
                        start.format("%H:%M").to_string()
                    }
                };
                let title = if item.summary.trim().is_empty() {
                    fl!("invite-untitled")
                } else {
                    item.summary.clone()
                };
                let mut text = widget::column::with_capacity(4)
                    .spacing(spacing.space_xxxs)
                    .push(widget::text::caption(when))
                    .push(widget::text::body(title));
                if let Some(place) = &item.location {
                    text = text.push(widget::text::caption(place.clone()));
                }
                if several_accounts
                    && let Some(account) = self.accounts.iter().find(|a| a.id == item.account)
                {
                    text = text.push(widget::text::caption(account.config.email.clone()));
                }
                list = list.push(
                    widget::container(text)
                        .padding(spacing.space_s)
                        .width(Length::Fill)
                        .class(cosmic::theme::Container::Card),
                );
            }
        }
        list.into()
    }

    /// Reads the address books' cards from the cache.
    pub(super) fn load_contacts(&mut self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let cards = tokio::task::spawn_blocking(move || service.book_contacts())
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            Message::ContactsLoaded(cards)
        })
    }

    /// The contacts panel: the address books' cards, narrowed by a search,
    /// each with Write and Show mail.
    pub(super) fn contacts_view(&self) -> Element<'_, Message> {
        /// Cards drawn at once; the search finds the rest.
        const SHOWN: usize = 200;
        let spacing = cosmic::theme::spacing();
        let search = widget::search_input(fl!("contacts-search"), self.contacts_filter.clone())
            .on_input(Message::ContactsFilter)
            .on_clear(Message::ContactsFilter(String::new()));
        let mut list = widget::column::with_capacity(SHOWN + 2)
            .spacing(spacing.space_xs)
            .push(search);
        let cards = match &self.contacts {
            None => {
                return list
                    .push(widget::text::body(fl!("contacts-loading")))
                    .into();
            }
            Some(Err(e)) => {
                return list
                    .push(widget::text::body(fl!(
                        "contacts-failed",
                        error = e.clone()
                    )))
                    .into();
            }
            Some(Ok(cards)) if cards.is_empty() => {
                return list
                    .push(widget::text::body(fl!("contacts-empty")))
                    .push(widget::text::caption(fl!("contacts-empty-hint")))
                    .into();
            }
            Some(Ok(cards)) => cards,
        };
        let filter = self.contacts_filter.trim().to_lowercase();
        let matching: Vec<&BookContact> = cards
            .iter()
            .filter(|c| {
                filter.is_empty()
                    || c.name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().contains(&filter))
                    || c.emails.iter().any(|e| e.to_lowercase().contains(&filter))
            })
            .collect();
        if matching.is_empty() {
            return list
                .push(widget::text::body(fl!("contacts-none-match")))
                .into();
        }
        list = list.push(widget::text::caption(fl!(
            "contacts-count",
            count = matching.len()
        )));
        let several_accounts = self.accounts.len() > 1;
        let pictures = self.pictures();
        for card in matching.iter().take(SHOWN) {
            let Some(first) = card.emails.first() else {
                continue;
            };
            let mut text = widget::column::with_capacity(card.emails.len() + 2)
                .spacing(spacing.space_xxxs)
                .width(Length::Fill)
                .push(widget::text::body(card.display().to_owned()));
            for email in &card.emails {
                if card.name.as_deref().is_some_and(|n| !n.trim().is_empty()) || email != first {
                    text = text.push(widget::text::caption(email.clone()));
                }
            }
            if several_accounts
                && let Some(account) = self.accounts.iter().find(|a| a.id == card.account)
            {
                text = text.push(
                    widget::text::caption(account.config.email.clone())
                        .class(cosmic::theme::Text::Accent),
                );
            }
            let actions = widget::row::with_capacity(2)
                .push(
                    widget::button::icon(icon::from_name("mail-message-new-symbolic"))
                        .tooltip(fl!("contacts-write"))
                        .on_press(Message::ComposeTo(first.clone())),
                )
                .push(
                    widget::button::icon(icon::from_name("edit-find-symbolic"))
                        .tooltip(fl!("contacts-show-mail"))
                        .on_press(Message::ShowMailWith(first.clone())),
                );
            list = list.push(
                widget::container(
                    widget::row::with_capacity(3)
                        .spacing(spacing.space_s)
                        .align_y(Alignment::Center)
                        .push(message_list::sender_avatar(
                            pictures,
                            card.name.as_deref().unwrap_or_default(),
                            first,
                        ))
                        .push(text)
                        .push(actions),
                )
                .padding(spacing.space_s)
                .width(Length::Fill)
                .class(cosmic::theme::Container::Card),
            );
        }
        if matching.len() > SHOWN {
            list = list.push(widget::text::caption(fl!("contacts-more")));
        }
        list.into()
    }

    /// Actions for several picked conversations.
    pub(super) fn bulk_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let action = |icon_name: &'static str, label: String, message: Message| {
            widget::button::standard(label)
                .leading_icon(icon::from_name(icon_name))
                .on_press(message)
        };
        let buttons = widget::flex_row(vec![
            action(
                "mail-archive-symbolic",
                fl!("archive"),
                Message::BulkMove(Some(Destination::Archive)),
            )
            .into(),
            action(
                "mail-mark-junk-symbolic",
                fl!("junk"),
                Message::BulkMove(Some(Destination::Junk)),
            )
            .into(),
            action(
                "user-trash-symbolic",
                fl!("delete"),
                Message::BulkMove(None),
            )
            .into(),
            action(
                "mail-read-symbolic",
                fl!("mark-read"),
                Message::BulkRead(false),
            )
            .into(),
            action(
                "mail-unread-symbolic",
                fl!("mark-unread"),
                Message::BulkRead(true),
            )
            .into(),
        ])
        .row_spacing(spacing.space_xs)
        .column_spacing(spacing.space_xs);
        let column = widget::column::with_capacity(4)
            .spacing(spacing.space_m)
            .align_x(Alignment::Center)
            .push(widget::text::title3(fl!(
                "picked-count",
                count = self.picked.len()
            )))
            .push(buttons)
            .push(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(widget::button::text(fl!("select-all")).on_press(Message::PickAll))
                    .push(
                        widget::button::text(fl!("clear-selection")).on_press(Message::ClearPicked),
                    ),
            );
        widget::container(column)
            .center(Length::Fill)
            .padding(spacing.space_l)
            .into()
    }

    /// Shown while the mail server cannot be reached: calm, with what
    /// happens next and Retry now.
    pub(super) fn offline_bar(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let mut text = widget::column::with_capacity(2)
            .spacing(spacing.space_xxxs)
            .width(Length::Fill)
            .push(widget::text::body(fl!("offline-title")))
            .push(widget::text::caption(fl!("offline-retrying")));
        if !self.queued.is_empty() {
            text = text.push(widget::text::caption(fl!(
                "offline-outbox",
                count = self.queued.len()
            )));
        }
        widget::container(
            widget::container(
                widget::row::with_capacity(3)
                    .spacing(spacing.space_s)
                    .align_y(Alignment::Center)
                    .push(icon::from_name("network-offline-symbolic").size(20))
                    .push(text)
                    .push(
                        // Always pressable: a sync under way may be stuck
                        // on a dead connection, and Retry starts afresh.
                        widget::button::standard(fl!("retry-now")).on_press(Message::RetryNow),
                    ),
            )
            .padding(spacing.space_s)
            .width(Length::Fill)
            .class(cosmic::theme::Container::Secondary),
        )
        .padding([spacing.space_xxs, spacing.space_s])
        .into()
    }
}

/// The agenda's days: today and the six after it.
fn agenda_days() -> Vec<chrono::NaiveDate> {
    let today = chrono::Local::now().date_naive();
    (0..7).map(|n| today + chrono::Duration::days(n)).collect()
}
