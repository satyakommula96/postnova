// SPDX-License-Identifier: GPL-3.0-only

//! The message list: one card per message.

use chrono::{Local, Utc};
use cosmic::iced::{Alignment, Color, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::{Account, MessageId, MessageSummary};

use super::lazy_rows::{Key, LazyRows};
use super::sidebar::ONE_LINE;
use crate::app::Message;
use crate::fl;

const AVATAR: f32 = 36.0;
/// How the list is drawn.
#[derive(Debug, Clone, Copy)]
pub struct ListStyle<'a> {
    /// One line per message, full width.
    pub compact: bool,
    /// Width of the list column, to fit text on one line.
    pub width: f32,
    /// Selection mode: checkboxes instead of avatars; clicks pick.
    pub selecting: bool,
    /// A mailbox is being read: an empty list is not "No messages" yet.
    pub loading: bool,
    /// The open folder's path; its Gmail label is not shown on cards.
    pub folder_label: Option<&'a str>,
    /// Contact photos and sender logos.
    pub pictures: Pictures<'a>,
    /// The window the list is in, for right-click menus.
    pub window: Option<cosmic::iced::window::Id>,
    /// Which rows have their right-click menu ready.
    pub menus: RowMenus,
    /// The Snoozed view: menus offer Unsnooze instead of Snooze.
    pub snoozed_view: bool,
    /// Every account's folders, for the colours picked for labels.
    pub folders:
        &'a std::collections::HashMap<mail_core::models::AccountId, Vec<mail_core::models::Folder>>,
    /// Conversations shown as trees of replies (Settings › Conversation
    /// tree): `None` when that is off; else the open ones, by the message
    /// their row shows.
    pub threads: Option<&'a Threads>,
}

/// The messages whose right-click menus are made. A menu is some 25
/// buttons: made for every row of a long list, they took 40 MB.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct RowMenus {
    /// The message the pointer came over last.
    pub pointed: Option<MessageId>,
    /// The one whose menu is open: it stays while the pointer moves on.
    pub open: Option<MessageId>,
}

impl RowMenus {
    fn has(self, id: MessageId) -> bool {
        self.pointed == Some(id) || self.open == Some(id)
    }
}

/// The open conversations of the list, by the message their row shows:
/// each message with how deep it sits in the tree of replies.
pub type Threads = std::collections::HashMap<MessageId, Vec<(usize, MessageSummary)>>;

/// How deep the tree goes before rows stop moving right.
const TREE_DEPTH: usize = 6;

/// The conversation in reply order: each message followed by its answers,
/// oldest first, with how deep it sits. Indexes into `conversation`, which
/// is oldest first. Messages answering none of the others start at the
/// left.
pub fn tree_order(
    conversation: &[MessageSummary],
    parents: &std::collections::HashMap<MessageId, MessageId>,
) -> Vec<(usize, usize)> {
    let index: std::collections::HashMap<MessageId, usize> = conversation
        .iter()
        .enumerate()
        .map(|(i, m)| (m.id, i))
        .collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); conversation.len()];
    let mut roots = Vec::new();
    for (i, m) in conversation.iter().enumerate() {
        match parents.get(&m.id).and_then(|p| index.get(p)) {
            Some(&p) if p != i => children[p].push(i),
            _ => roots.push(i),
        }
    }
    let mut out = Vec::with_capacity(conversation.len());
    let mut seen = vec![false; conversation.len()];
    let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&i| (0, i)).collect();
    loop {
        while let Some((depth, i)) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            out.push((depth, i));
            stack.extend(children[i].iter().rev().map(|&c| (depth + 1, c)));
        }
        // Replies that only answer each other (a loop) are shown too.
        match seen.iter().position(|s| !s) {
            Some(i) => stack.push((0, i)),
            None => break,
        }
    }
    out
}

/// Downloaded sender logos, by organisation domain.
pub type Logos = std::collections::HashMap<String, widget::image::Handle>;

/// Photos from the address books, by lower-case address.
pub type Photos = std::collections::HashMap<String, widget::image::Handle>;

/// What can stand in for a sender's initials: the photo on their contact
/// card, else their organisation's logo (when logos are turned on).
#[derive(Debug, Clone, Copy)]
pub struct Pictures<'a> {
    pub photos: &'a Photos,
    pub logos: Option<&'a Logos>,
}

/// Approximate width of one character of caption text, used to tell how
/// many labels fit.
const CAPTION_CHAR_PX: f32 = 6.2;
/// Gmail labels shown on a card; more would crowd out the preview.
const MAX_LABELS: usize = 2;

pub fn view<'a>(
    messages: &'a [MessageSummary],
    selected: Option<MessageId>,
    picked: &'a std::collections::HashSet<MessageId>,
    accounts: &'a [Account],
    show_account: bool,
    searching: bool,
    style: ListStyle<'a>,
) -> Element<'a, Message> {
    let ListStyle {
        compact,
        width,
        selecting,
        loading,
        folder_label,
        pictures,
        window,
        menus,
        snoozed_view,
        folders,
        threads,
    } = style;
    let spacing = cosmic::theme::spacing();

    if messages.is_empty() {
        // Blank while a mailbox is read, not "No messages" for a moment.
        if loading {
            return widget::space::vertical().height(Length::Fill).into();
        }
        return widget::container(widget::text::body(if searching {
            fl!("no-results")
        } else {
            fl!("no-messages")
        }))
        .center(Length::Fill)
        .into();
    }

    // The replies of an open conversation are rows of their own.
    let rows: Vec<(&'a MessageSummary, Option<usize>)> = messages
        .iter()
        .flat_map(|m| {
            let replies = threads.and_then(|t| t.get(&m.id)).into_iter().flatten();
            std::iter::once((m, None)).chain(replies.map(|(depth, reply)| (reply, Some(*depth))))
        })
        .collect();
    let keys = rows
        .iter()
        .map(|(m, depth)| row_key(m.id, depth.is_some(), compact))
        .collect();
    let make = move |i: usize| -> Element<'a, Message> {
        let (m, depth) = rows[i];
        if let Some(depth) = depth {
            return tree_row(m, depth, selected == Some(m.id), pictures);
        }
        let account = show_account
            .then(|| accounts.iter().find(|a| a.id == m.account_id))
            .flatten()
            .map(|a| (a.title(), a.color));
        let replies = threads.and_then(|t| t.get(&m.id));
        // In an open conversation the selected reply is highlighted, not
        // the conversation's row.
        let highlighted = (selected == Some(m.id) && replies.is_none()) || picked.contains(&m.id);
        let check = selecting.then(|| picked.contains(&m.id));
        let labels: Vec<Label<'_>> = m
            .labels
            .iter()
            .map(String::as_str)
            .filter(|l| Some(*l) != folder_label)
            .take(MAX_LABELS)
            .map(|name| {
                // A colour the user picked for the label's folder.
                let color = folders
                    .get(&m.account_id)
                    .into_iter()
                    .flatten()
                    .find(|f| f.path == name)
                    .and_then(|f| f.color);
                (name, color)
            })
            .collect();
        let face = match check {
            Some(checked) => picker(m.id, checked, if compact { 24.0 } else { AVATAR }),
            None if compact => small_avatar(pictures, &m.from.display(), &m.from.email),
            None => sender_avatar(pictures, &m.from.display(), &m.from.email),
        };
        // A conversation's row opens and closes its tree of replies.
        let face = if threads.is_some() && m.thread_count > 1 && check.is_none() {
            widget::row::with_capacity(2)
                .spacing(spacing.space_xxs)
                .align_y(Alignment::Center)
                .push(
                    widget::button::icon(icon::from_name(if replies.is_some() {
                        "pan-down-symbolic"
                    } else {
                        "pan-end-symbolic"
                    }))
                    .on_press(Message::ToggleThread(m.id)),
                )
                .push(face)
                .into()
        } else {
            face
        };
        let item = if compact {
            compact_row(m, highlighted, account, width, face, labels)
        } else {
            card(m, highlighted, account, width, face, labels)
        };
        // Middle-click opens the message in a new tab; right-click shows
        // what can be done with it.
        let item = cosmic::iced::widget::mouse_area(item)
            .on_middle_press(Message::OpenInTab(m.id))
            .on_enter(Message::PointAtRow(m.id))
            // After scrolling, a row can be under a pointer that did not
            // move. The menu opens when the button is let go.
            .on_right_press(Message::PointAtRow(m.id));
        // Dragged onto a folder in the sidebar, it moves there.
        let (drag, label) = (MessageDrag(m.id), drag_label(m, picked));
        let item = widget::dnd_source::<Message, MessageDrag>(item)
            .drag_content(move || drag)
            .drag_icon(move |_| {
                let icon: Element<'static, ()> =
                    widget::container(widget::text::body(label.clone()))
                        .padding([4, 12])
                        .class(cosmic::theme::Container::Secondary)
                        .into();
                let state = icon.as_widget().state();
                // Beside the pointer, wherever the row was taken hold of.
                (icon, state, cosmic::iced::Vector::new(-12.0, -12.0))
            });
        widget::context_menu(item, menus.has(m.id).then(|| row_menu(m, snoozed_view)))
            .on_open(Message::RowMenuOpen(Some(m.id)))
            .on_close(Message::RowMenuOpen(None))
            .window_id(window.unwrap_or(cosmic::iced::window::Id::NONE))
            .on_surface_action(Message::Surface)
            .into()
    };

    widget::scrollable(
        LazyRows::new(keys, make)
            .keep(menus.open.map(|id| row_key(id, false, compact)))
            .spacing(spacing.space_xxs)
            .padding([spacing.space_xs, spacing.space_s]),
    )
    .height(Length::Fill)
    .into()
}

/// A row of the list. Cards, lines of the compact list and replies each
/// have a height of their own.
fn row_key(id: MessageId, reply: bool, compact: bool) -> Key<MessageId> {
    let kind = if reply { 2 } else { u8::from(compact) };
    Key { id, kind }
}

/// A conversation dragged out of the list, to drop on a folder. Only
/// Postnova knows the type, so nothing of it reaches other apps.
pub const MESSAGE_MIME: &str = "application/x-postnova-message";

#[derive(Clone, Copy)]
struct MessageDrag(MessageId);

impl cosmic::iced::clipboard::mime::AsMimeTypes for MessageDrag {
    fn available(&self) -> std::borrow::Cow<'static, [String]> {
        std::borrow::Cow::Owned(vec![MESSAGE_MIME.to_owned()])
    }

    fn as_bytes(&self, mime_type: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
        (mime_type == MESSAGE_MIME).then(|| self.0.to_string().into_bytes().into())
    }
}

/// The conversation dropped, from what [`MessageDrag`] carried.
pub fn dropped_message(data: &[u8]) -> Option<MessageId> {
    std::str::from_utf8(data).ok()?.trim().parse().ok()
}

/// What follows the pointer while a row is dragged: the subject, or how
/// many conversations when it is one of several picked.
fn drag_label(m: &MessageSummary, picked: &std::collections::HashSet<MessageId>) -> String {
    const LONGEST: usize = 40;
    if picked.len() > 1 && picked.contains(&m.id) {
        return fl!("dragged-conversations", count = picked.len());
    }
    let subject = m.subject.trim();
    if subject.is_empty() {
        fl!("no-subject")
    } else if subject.chars().count() > LONGEST {
        let start: String = subject.chars().take(LONGEST).collect();
        format!("{}…", start.trim_end())
    } else {
        subject.to_owned()
    }
}

/// One message of an open conversation: indented under the one it
/// answers, with its sender, first line and date. Clicking it shows that
/// message alone, and Reply answers it.
fn tree_row<'a>(
    m: &'a MessageSummary,
    depth: usize,
    selected: bool,
    pictures: Pictures<'_>,
) -> Element<'a, Message> {
    use cosmic::iced::widget::text::Wrapping;
    let spacing = cosmic::theme::spacing();
    let sender = m.from.display();
    let sender = if m.unread {
        widget::text::heading(sender.into_owned())
    } else {
        widget::text::body(sender.into_owned())
    }
    .wrapping(Wrapping::None);
    let mut row = widget::row::with_capacity(6)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(
            widget::space::horizontal()
                .width(Length::Fixed((depth.min(TREE_DEPTH) as f32 + 1.0) * 16.0)),
        );
    if depth > 0 {
        row = row.push(icon::from_name("mail-replied-symbolic").size(14));
    }
    let row = row
        .push(small_avatar(pictures, &m.from.display(), &m.from.email))
        .push(widget::container(sender).max_width(180.0).clip(true))
        .push(
            widget::container(widget::text::caption(m.preview.as_str()).wrapping(Wrapping::None))
                .width(Length::Fill)
                .clip(true),
        )
        .push(widget::text::caption(short_date(m.date)).wrapping(Wrapping::None));
    widget::button::custom(row)
        .on_press(Message::OpenInThread(m.id))
        .class(card_class(selected, m.unread))
        .padding([spacing.space_xxs, spacing.space_s])
        .width(Length::Fill)
        .into()
}

/// The right-click menu of a message in the list.
fn row_menu(m: &MessageSummary, snoozed_view: bool) -> Vec<widget::menu::Tree<Message>> {
    use crate::app::ComposeKind;
    use crate::app::{PdfFor, SnoozeUntil};
    use mail_core::compose::ReplyKind;
    use mail_core::service::Destination;
    let item = |label: String, message: Message| {
        widget::menu::Tree::new(Element::from(
            widget::menu::menu_button(vec![widget::text::body(label).into()]).on_press(message),
        ))
    };
    let divider = || widget::menu::Tree::new(Element::from(widget::divider::horizontal::light()));
    let mut items = vec![
        item(fl!("menu-open"), Message::Open(m.id)),
        item(fl!("menu-open-in-tab"), Message::OpenInTab(m.id)),
        divider(),
        item(
            fl!("reply"),
            Message::Compose(ComposeKind::Reply(m.id, ReplyKind::Sender)),
        ),
        item(
            fl!("reply-all"),
            Message::Compose(ComposeKind::Reply(m.id, ReplyKind::All)),
        ),
        item(fl!("forward"), Message::Compose(ComposeKind::Forward(m.id))),
    ];
    if !m.from.email.is_empty() {
        items.extend([
            item(
                fl!("menu-copy-address"),
                Message::CopyAddress(m.from.email.clone()),
            ),
            item(
                fl!("menu-write-to"),
                Message::ComposeTo(m.from.email.clone()),
            ),
            item(
                fl!("block-sender"),
                Message::BlockSender(m.from.email.clone()),
            ),
            item(
                fl!("rule-from-message"),
                Message::Rule(crate::app::RuleMsg::FromMessage(m.id)),
            ),
        ]);
    }
    items.extend([
        divider(),
        item(
            if m.unread {
                fl!("mark-read")
            } else {
                fl!("mark-unread")
            },
            Message::SetUnread(m.id, !m.unread),
        ),
        item(
            if m.flagged {
                fl!("menu-unstar")
            } else {
                fl!("menu-star")
            },
            Message::SetFlagged(m.id, !m.flagged),
        ),
        divider(),
    ]);
    if snoozed_view {
        items.push(item(fl!("unsnooze"), Message::Unsnooze(m.id)));
    } else {
        items.extend([
            item(
                fl!("snooze-later-today"),
                Message::Snooze(m.id, SnoozeUntil::LaterToday),
            ),
            item(
                fl!("snooze-tomorrow"),
                Message::Snooze(m.id, SnoozeUntil::Tomorrow),
            ),
            item(
                fl!("snooze-next-week"),
                Message::Snooze(m.id, SnoozeUntil::NextWeek),
            ),
        ]);
    }
    items.extend([
        divider(),
        item(fl!("print"), Message::MakePdf(m.id, PdfFor::Print)),
        item(fl!("save-as-pdf"), Message::MakePdf(m.id, PdfFor::Save)),
        item(fl!("save-as-eml"), Message::SaveEml(m.id)),
        divider(),
        item(fl!("archive"), Message::Move(m.id, Destination::Archive)),
        item(fl!("junk"), Message::Move(m.id, Destination::Junk)),
        item(fl!("delete"), Message::Delete(m.id)),
    ]);
    items
}

/// The star on a starred message: clicking it removes the star. (No
/// tooltip: inside the scrolling list it was drawn far from the star.)
fn star<'a>(m: &MessageSummary) -> Element<'a, Message> {
    widget::button::icon(icon::from_name("starred-symbolic").size(14))
        .extra_small()
        .padding(0)
        .on_press(Message::SetFlagged(m.id, false))
        .into()
}

fn card<'a>(
    m: &'a MessageSummary,
    selected: bool,
    account: Option<(&'a str, [u8; 3])>,
    width: f32,
    face: Element<'a, Message>,
    labels: Vec<Label<'_>>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();

    // Beside the avatar, the card's and list's padding, the date and the
    // marks: a long name stops short of the unread dot.
    let marks = [m.answered, m.has_attachments, m.flagged, m.thread_count > 1];
    let marks_px = marks.iter().filter(|shown| **shown).count() as f32 * 26.0;
    let sender_px = (width - AVATAR - 64.0 - DATE_PX - marks_px - 16.0).max(80.0);

    // Unread mail stands out: sender and subject in the accent colour.
    let sender = if m.unread {
        widget::text::heading(m.from.display()).class(cosmic::theme::Text::Accent)
    } else {
        widget::text::body(m.from.display())
    }
    .wrapping(cosmic::iced::widget::text::Wrapping::None)
    .ellipsize(ONE_LINE);
    let mut sender = widget::row::with_capacity(2)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center)
        .push(widget::container(sender).max_width(sender_px));
    if m.unread {
        sender = sender.push(dot(None, 7.0));
    }
    // The sender takes what the marks and the date leave it.
    let mut top = widget::row::with_capacity(5)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center)
        .push(sender.width(Length::Fill));
    top = top.push_maybe(markers(m));
    if m.flagged {
        top = top.push(star(m));
    }
    if m.thread_count > 1 {
        top = top.push(
            widget::container(widget::text::caption(m.thread_count.to_string()))
                .padding([0, 6])
                .class(cosmic::theme::Container::Secondary),
        );
    }
    top = top.push(widget::text::caption(short_date(m.date)));

    let subject = if m.subject.is_empty() {
        fl!("no-subject")
    } else {
        m.subject.clone()
    };
    let subject = if m.unread {
        widget::text::heading(subject).class(cosmic::theme::Text::Accent)
    } else {
        widget::text::body(subject)
    }
    .wrapping(cosmic::iced::widget::text::Wrapping::None)
    .width(Length::Fill)
    .ellipsize(ONE_LINE);

    // The account keeps its place; the chips and then the preview are cut
    // to the room beside it.
    let code = code_chip(m);
    let mut room = width - AVATAR - 64.0;
    if account.is_some() {
        room -= ACCOUNT_PX + f32::from(spacing.space_xs);
    }
    if code.is_some() {
        room -= 80.0;
    }
    let most = labels_that_fit(labels.iter().map(|(name, _)| *name), room);
    let mut about = widget::row::with_capacity(4)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push_maybe(code);
    for label in labels.into_iter().take(most) {
        about = about.push(label_chip(label));
    }
    about = about.push(
        widget::text::caption(m.preview.as_str())
            .wrapping(cosmic::iced::widget::text::Wrapping::None)
            .width(Length::Fill)
            .ellipsize(ONE_LINE),
    );
    let mut bottom = widget::row::with_capacity(2)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(widget::container(about).width(Length::Fill).clip(true));
    if let Some((name, color)) = account {
        bottom = bottom.push(widget::container(account_tag(name, color)).max_width(ACCOUNT_PX));
    }

    let text = widget::column::with_capacity(3)
        .spacing(spacing.space_xxxs)
        .width(Length::Fill)
        .push(top)
        .push(subject)
        .push(bottom);

    let content = widget::row::with_capacity(2)
        .spacing(spacing.space_s)
        .align_y(Alignment::Start)
        .push(face)
        .push(text);

    widget::button::custom(content)
        .on_press(Message::ListClick(m.id))
        .class(card_class(selected, m.unread))
        .padding([spacing.space_xs, spacing.space_s])
        .width(Length::Fill)
        .into()
}

/// How many of these labels a card has room for: as many as show whole,
/// and the first in any case.
fn labels_that_fit<'a>(names: impl Iterator<Item = &'a str>, room: f32) -> usize {
    let mut left = room;
    names
        .take_while(|name| {
            let letters = label_name(name).chars().count().min(LABEL_CHARS);
            left -= letters as f32 * CAPTION_CHAR_PX + 24.0;
            left >= 0.0
        })
        .count()
        .max(1)
}

/// A single-line card for the compact, full-width list. Every row shares
/// one grid, so senders, subjects and previews line up in columns: chips
/// sit inside the preview's column and the icons in a slot of their own.
/// Text is cut to fit `width`, so no row grows taller than one line; the
/// preview is the first to go when the window is narrow.
fn compact_row<'a>(
    m: &'a MessageSummary,
    selected: bool,
    account: Option<(&'a str, [u8; 3])>,
    width: f32,
    face: Element<'a, Message>,
    labels: Vec<Label<'_>>,
) -> Element<'a, Message> {
    use cosmic::iced::widget::text::Wrapping;
    let spacing = cosmic::theme::spacing();
    let gap = f32::from(spacing.space_s);
    let strong = |t: String| {
        if m.unread {
            widget::text::heading(t)
        } else {
            widget::text::body(t)
        }
        .wrapping(Wrapping::None)
        .ellipsize(ONE_LINE)
    };

    let code = code_chip(m);
    let fit = compact_fit(width, account.is_some(), code.is_some(), labels.len(), gap);

    let mut sender = widget::row::with_capacity(2)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center)
        .push(
            // Stops short of the unread dot.
            widget::container(strong(m.from.display().into_owned()))
                .max_width(fit.sender_px - 12.0),
        );
    if m.unread {
        sender = sender.push(dot(None, 7.0));
    }
    let subject = if m.subject.is_empty() {
        fl!("no-subject")
    } else {
        m.subject.clone()
    };

    // Chips first, then as much of the preview as fits.
    let mut preview = widget::row::with_capacity(4)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center);
    if fit.preview {
        preview = preview.push_maybe(code);
        if fit.labels {
            for label in labels {
                preview = preview.push(label_chip(label));
            }
        }
        preview = preview.push(
            widget::text::caption(m.preview.as_str())
                .wrapping(Wrapping::None)
                .width(Length::Fill)
                .ellipsize(ONE_LINE),
        );
    }

    // Thread size, replied and attachment marks, star: right-aligned in a
    // slot every row has, so they never push the columns about.
    let mut marks = widget::row::with_capacity(3)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center);
    if m.thread_count > 1 {
        marks = marks.push(
            widget::container(widget::text::caption(m.thread_count.to_string()))
                .padding([0, 6])
                .class(cosmic::theme::Container::Secondary),
        );
    }
    marks = marks.push_maybe(markers(m));
    if m.flagged {
        marks = marks.push(star(m));
    }

    let mut row = widget::row::with_capacity(8)
        .spacing(spacing.space_s)
        .align_y(Alignment::Center)
        .push(face)
        .push(
            widget::container(sender)
                .width(Length::Fixed(fit.sender_px))
                .clip(true),
        )
        .push(
            widget::container(strong(subject))
                .width(if fit.preview {
                    Length::Fixed(fit.subject_px)
                } else {
                    // All that the slots after it leave.
                    Length::Fill
                })
                .clip(true),
        )
        .push_maybe(
            fit.preview
                .then(|| widget::container(preview).width(Length::Fill).clip(true)),
        )
        .push(
            widget::container(marks)
                .width(Length::Fixed(MARKS_PX))
                .align_x(Alignment::End),
        );
    if let Some((name, color)) = account {
        row = row.push(
            widget::container(account_tag(name, color))
                .width(Length::Fixed(ACCOUNT_PX))
                .clip(true),
        );
    }
    row = row.push(
        widget::container(widget::text::caption(short_date(m.date)).wrapping(Wrapping::None))
            .width(Length::Fixed(DATE_PX))
            .align_x(Alignment::End),
    );

    widget::button::custom(row)
        .on_press(Message::ListClick(m.id))
        .class(card_class(selected, m.unread))
        .padding([spacing.space_xs, spacing.space_s])
        .width(Length::Fill)
        .into()
}

/// Width of the date at the end of a compact row.
const DATE_PX: f32 = 56.0;
/// The slot for thread size, replied, attachment and star.
const MARKS_PX: f32 = 84.0;
/// The account's tag, in the combined views.
const ACCOUNT_PX: f32 = 110.0;

/// How the text of one compact row is shared out.
#[derive(Debug, PartialEq)]
struct CompactFit {
    sender_px: f32,
    subject_px: f32,
    /// There is room for the preview.
    preview: bool,
    labels: bool,
}

/// Shares the row's width between sender, subject and preview after the
/// fixed slots (avatar, marks, account, date) have taken theirs. The
/// columns depend on the width alone, never on the message, so every row
/// lines up.
fn compact_fit(width: f32, account: bool, code: bool, labels: usize, gap: f32) -> CompactFit {
    // Card and list padding on both sides, and the scrollbar.
    let mut room = width - 4.0 * gap - 20.0;
    room -= AVATAR + gap;
    room -= MARKS_PX + gap;
    room -= DATE_PX + gap;
    if account {
        room -= ACCOUNT_PX + gap;
    }
    let room = room.max(160.0);

    let sender_px = (room * 0.2).clamp(96.0, 200.0);
    let rest = room - sender_px - 2.0 * gap;
    // Below this the preview would be a few words: give it all to the subject.
    let (subject_px, preview_px) = if rest < 420.0 {
        (rest.max(64.0), 0.0)
    } else {
        let subject = (rest * 0.42).clamp(260.0, 560.0);
        (subject, rest - subject)
    };
    // Chips come out of the preview's column, labels only with room to spare.
    let mut text_px = preview_px;
    if code {
        text_px -= 110.0 + gap;
    }
    let labels_px = labels as f32 * (100.0 + gap);
    let show_labels = labels > 0 && text_px - labels_px > 240.0;
    CompactFit {
        sender_px,
        subject_px,
        preview: preview_px > 0.0,
        labels: show_labels,
    }
}

/// A verification code found in the message, shown as a chip that copies it.
fn code_chip<'a>(m: &MessageSummary) -> Option<Element<'a, Message>> {
    let code = mail_core::parse::verification_code(&m.subject, &m.preview)?;
    Some(
        widget::button::custom(
            widget::row::with_capacity(2)
                .spacing(4)
                .align_y(Alignment::Center)
                .push(icon::from_name("dialog-password-symbolic").size(14))
                .push(widget::text::caption_heading(code.clone())),
        )
        .class(cosmic::theme::Button::Standard)
        .padding([2, 8])
        .on_press(Message::CopyCode(code))
        .into(),
    )
}

fn small_avatar<'a>(pictures: Pictures<'_>, name: &str, email: &str) -> Element<'a, Message> {
    widget::container(sender_avatar(pictures, name, email))
        .width(Length::Fixed(AVATAR))
        .height(Length::Fixed(AVATAR))
        .into()
}

/// Card background, with an accent outline when selected and a faint
/// accent wash when unread.
fn card_class(selected: bool, unread: bool) -> cosmic::theme::Button {
    card_style(selected, unread)
}

fn card_style(selected: bool, unread: bool) -> cosmic::theme::Button {
    let style = move |hovered: bool, theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(theme.transparent).component;
        let mut s = cosmic::widget::button::Style::new();
        s.border_radius = cosmic.corner_radii.radius_m.into();
        s.text_color = Some(component.on.into());
        s.icon_color = Some(component.on.into());
        let surface: Color = if hovered {
            component.hover.into()
        } else {
            component.base.into()
        };
        let accent: Color = cosmic.accent.base.into();
        match selected {
            true => {
                // Accent-tinted surface with an accent outline.
                let tint = Color { a: 0.16, ..accent };
                let mix = |a: f32, b: f32| a * (1.0 - tint.a) + b * tint.a;
                s.background = Some(
                    Color::from_rgb(
                        mix(surface.r, tint.r),
                        mix(surface.g, tint.g),
                        mix(surface.b, tint.b),
                    )
                    .into(),
                );
                s.border_width = 1.5;
                s.border_color = accent;
            }
            false => {
                let wash = if unread { 0.07 } else { 0.0 };
                let mix = |a: f32, b: f32| a * (1.0 - wash) + b * wash;
                s.background = Some(
                    Color::from_rgb(
                        mix(surface.r, accent.r),
                        mix(surface.g, accent.g),
                        mix(surface.b, accent.b),
                    )
                    .into(),
                );
                s.border_width = 1.0;
                s.border_color = if unread {
                    Color { a: 0.45, ..accent }
                } else {
                    Color::from(cosmic.background(theme.transparent).divider)
                };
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

/// Which account a message came to, in the combined folders: a dot in the
/// account's colour and its name.
fn account_tag<'a>(name: &'a str, [r, g, b]: [u8; 3]) -> Element<'a, Message> {
    let color = Color::from_rgb8(r, g, b);
    let dot = widget::container(widget::Space::new().width(8).height(8)).class(
        cosmic::theme::Container::custom(move |_| cosmic::iced::widget::container::Style {
            background: Some(color.into()),
            border: cosmic::iced::Border {
                radius: 4.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }),
    );
    widget::row::with_capacity(2)
        .spacing(4)
        .align_y(Alignment::Center)
        .push(dot)
        .push(
            widget::text::caption(name)
                .wrapping(cosmic::iced::widget::text::Wrapping::None)
                .ellipsize(ONE_LINE),
        )
        .into()
}

/// A label's name and the colour picked for it, if any.
type Label<'a> = (&'a str, Option<[u8; 3]>);

/// A Gmail label as a small tinted pill, in the colour picked for it or
/// one chosen from its name.
fn label_chip<'a>((label, picked): Label<'_>) -> Element<'a, Message> {
    let hue = label
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    let [r, g, b] = picked.unwrap_or(LABEL_COLORS[hue as usize % LABEL_COLORS.len()]);
    let color = Color::from_rgb8(r, g, b);
    widget::container(
        widget::text::caption(truncate(label_name(label), LABEL_CHARS))
            .class(cosmic::theme::Text::Color(color))
            .wrapping(cosmic::iced::widget::text::Wrapping::None)
            .ellipsize(ONE_LINE),
    )
    .padding([0, 6])
    .class(cosmic::theme::Container::custom(move |_| {
        cosmic::iced::widget::container::Style {
            background: Some(Color { a: 0.14, ..color }.into()),
            border: cosmic::iced::Border {
                radius: 8.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }))
    .into()
}

/// The most letters of a label shown.
const LABEL_CHARS: usize = 16;

/// Nested labels ("Clients/Acme") show their last part.
fn label_name(label: &str) -> &str {
    label.rsplit('/').next().unwrap_or(label)
}

const LABEL_COLORS: [[u8; 3]; 6] = [
    [0x1a, 0x73, 0xe8],
    [0x18, 0x80, 0x38],
    [0xc5, 0x22, 0x1f],
    [0x8e, 0x24, 0xaa],
    [0xe3, 0x74, 0x00],
    [0x00, 0x7b, 0x83],
];

/// Replied and attachment icons, when either applies.
fn markers<'a>(m: &MessageSummary) -> Option<Element<'a, Message>> {
    if !m.answered && !m.has_attachments {
        return None;
    }
    let mut row = widget::row::with_capacity(2).spacing(2);
    if m.answered {
        row = row.push(widget::tooltip(
            icon::from_name("mail-replied-symbolic").size(14),
            widget::text::caption(fl!("replied")),
            widget::tooltip::Position::Bottom,
        ));
    }
    if m.has_attachments {
        row = row.push(widget::tooltip(
            icon::from_name("mail-attachment-symbolic").size(14),
            widget::text::caption(fl!("has-attachments")),
            widget::tooltip::Position::Bottom,
        ));
    }
    Some(row.into())
}

/// The selection-mode checkbox shown in place of the avatar.
fn picker<'a>(id: MessageId, checked: bool, size: f32) -> Element<'a, Message> {
    widget::container(widget::checkbox(checked).on_toggle(move |_| Message::ListClick(id)))
        .center(Length::Fixed(size))
        .into()
}

/// The sender's contact photo, else their logo when one was downloaded,
/// otherwise [`avatar`].
pub(crate) fn sender_avatar<'a>(
    pictures: Pictures<'_>,
    name: &str,
    email: &str,
) -> Element<'a, Message> {
    if let Some(photo) = pictures.photos.get(&email.to_lowercase()) {
        return widget::image(photo.clone())
            .width(Length::Fixed(AVATAR))
            .height(Length::Fixed(AVATAR))
            .border_radius(AVATAR / 2.0)
            .into();
    }
    let logo = pictures
        .logos
        .and_then(|l| crate::logos::domain_for(email).and_then(|d| l.get(&d)));
    let Some(handle) = logo else {
        return avatar(name, email);
    };
    // On a white disc so dark and transparent icons stay visible.
    widget::container(
        widget::image(handle.clone())
            .width(Length::Fixed(AVATAR * 0.7))
            .height(Length::Fixed(AVATAR * 0.7)),
    )
    .center(Length::Fixed(AVATAR))
    .class(cosmic::theme::Container::custom(|theme| {
        cosmic::iced::widget::container::Style {
            background: Some(Color::WHITE.into()),
            border: cosmic::iced::Border {
                radius: (AVATAR / 2.0).into(),
                width: 1.0,
                color: theme.cosmic().bg_divider().into(),
            },
            ..Default::default()
        }
    }))
    .into()
}

pub(crate) fn avatar<'a>(name: &str, email: &str) -> Element<'a, Message> {
    const PALETTE: [[u8; 3]; 8] = [
        [0x3d, 0x7e, 0xd9],
        [0x2a, 0x9d, 0x8f],
        [0xe7, 0x6f, 0x51],
        [0x8e, 0x5c, 0xc4],
        [0xd6, 0x4f, 0x7a],
        [0x4c, 0x9a, 0x3f],
        [0xc2, 0x8a, 0x1e],
        [0x5a, 0x6b, 0x7d],
    ];
    let hash = email
        .to_lowercase()
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    let [r, g, b] = PALETTE[hash as usize % PALETTE.len()];
    let color = Color::from_rgb8(r, g, b);
    widget::container(
        widget::text::heading(initials(name)).class(cosmic::theme::Text::Color(Color::WHITE)),
    )
    .center(Length::Fixed(AVATAR))
    .class(cosmic::theme::Container::custom(move |_| {
        cosmic::iced::widget::container::Style {
            background: Some(color.into()),
            border: cosmic::iced::Border {
                radius: (AVATAR / 2.0).into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }))
    .into()
}

fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '@' || c == '.')
        .filter(|w| w.chars().next().is_some_and(char::is_alphanumeric))
        .collect();
    let letters: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(1).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    letters.to_uppercase()
}

/// A small filled circle; accent coloured when `rgb` is `None`.
fn dot<'a>(rgb: Option<[u8; 3]>, size: f32) -> Element<'a, Message> {
    widget::container(widget::Space::new().width(size).height(size))
        .class(cosmic::theme::Container::custom(
            move |theme: &cosmic::Theme| {
                let color = match rgb {
                    Some([r, g, b]) => Color::from_rgb8(r, g, b),
                    None => theme.cosmic().accent.base.into(),
                };
                cosmic::iced::widget::container::Style {
                    background: Some(color.into()),
                    border: cosmic::iced::Border {
                        radius: (size / 2.0).into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            },
        ))
        .into()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

fn short_date(date: chrono::DateTime<Utc>) -> String {
    let local = date.with_timezone(&Local);
    let now = Local::now();
    if local.date_naive() == now.date_naive() {
        local.format("%H:%M").to_string()
    } else if (now.date_naive() - local.date_naive()).num_days() < 7 {
        local.format("%a").to_string()
    } else {
        local.format("%b %-d").to_string()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn initials_from_names_and_addresses() {
        assert_eq!(initials("Ada Lovelace"), "AL");
        assert_eq!(initials("WeWork"), "W");
        assert_eq!(initials("noreply@wework.com"), "NC");
        assert_eq!(initials("John Q. Public"), "JP");
        assert_eq!(initials(""), "?");
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate("héllo wörld", 6), "héllo…");
        assert_eq!(truncate("short", 10), "short");
    }

    pub(crate) fn summary() -> MessageSummary {
        MessageSummary {
            id: 1,
            account_id: 1,
            folder_id: 1,
            uid: 1,
            from: mail_core::models::Address {
                name: None,
                email: "dev.bot@example.com".into(),
            },
            to: vec![],
            cc: vec![],
            subject: "Validation pipeline [OS: 2.2] [BQ-TPC-DS]".into(),
            preview: "Release validation — pipeline failed after 5h 20m".into(),
            date: Utc::now(),
            unread: false,
            flagged: false,
            message_id: None,
            thread_key: None,
            answered: false,
            has_attachments: false,
            labels: vec![],
            thread_count: 1,
        }
    }

    #[test]
    fn replies_sit_under_the_message_they_answer() {
        // 1 ← 2 ← 3, 1 ← 4; 5 answers nothing here; 6 and 7 answer each
        // other (a loop) and still show.
        let convo: Vec<MessageSummary> = (1..=7)
            .map(|id| MessageSummary { id, ..summary() })
            .collect();
        let parents = std::collections::HashMap::from([(2, 1), (3, 2), (4, 1), (6, 7), (7, 6)]);
        let order: Vec<(usize, i64)> = super::tree_order(&convo, &parents)
            .into_iter()
            .map(|(depth, i)| (depth, convo[i].id))
            .collect();
        assert_eq!(
            order,
            [(0, 1), (1, 2), (2, 3), (1, 4), (0, 5), (0, 6), (1, 7)]
        );
    }

    #[test]
    fn a_card_shows_the_labels_it_has_room_for() {
        let fit = |names: &[&str], room| labels_that_fit(names.iter().copied(), room);
        assert_eq!(fit(&["Work", "Clients/Acme"], 160.0), 2);
        assert_eq!(fit(&["Northwind Trading", "Quarterly reports"], 160.0), 1);
        assert_eq!(fit(&["Northwind Trading"], 40.0), 1, "never none");
    }

    #[test]
    fn narrow_compact_rows_drop_the_preview() {
        let fit = compact_fit(640.0, false, false, 0, 12.0);
        assert!(!fit.preview);
        assert!(fit.subject_px > 150.0);
    }

    #[test]
    fn wide_compact_rows_share_subject_and_preview() {
        let fit = compact_fit(1600.0, false, false, 0, 12.0);
        assert!(fit.preview);
        assert!(fit.sender_px <= 200.0);
        // Never wider than the row: the parts and the fixed bits fit.
        assert!(fit.sender_px + fit.subject_px < 1600.0 - AVATAR - DATE_PX);
    }
}
