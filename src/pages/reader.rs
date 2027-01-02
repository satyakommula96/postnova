// SPDX-License-Identifier: GPL-3.0-only

//! The reading pane: a whole conversation, oldest message first. Older
//! messages are collapsed to one line; the newest and unread ones are open.

use std::collections::{HashMap, HashSet};

use chrono::Local;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::calendar::{Invite, Method, PartStat, When};
use mail_core::document::Block;
use mail_core::models::{Address, FolderRole, MessageId, MessageSummary};
use mail_core::service::Destination;

use crate::app::{BodyState, ComposeKind, Message};
use crate::fl;
use crate::pages::html_view::{self, PageState};

/// Rendering state of HTML messages, passed through to each message.
#[derive(Clone, Copy)]
pub struct Html<'a> {
    pub pages: &'a HashMap<MessageId, PageState>,
    pub remote_allowed: &'a HashSet<MessageId>,
    /// Trusting a sender with images is offered.
    pub offer_trust: bool,
    pub simple: &'a HashSet<MessageId>,
    /// Messages whose full recipient list is shown.
    pub recipients_open: &'a HashSet<MessageId>,
    /// The user's own addresses, shown as "me".
    pub me: &'a [String],
    /// Width available to a rendered email, in logical pixels.
    pub sheet_width: f32,
    /// Messages fitted to the pane width instead of shown at 100%.
    pub fit_width: &'a HashSet<MessageId>,
    /// Replies whose quoted history is switched from its default.
    pub show_quoted: &'a HashSet<MessageId>,
    /// The open conversation has more than one message.
    pub in_thread: bool,
    /// Per account: "Move to…" label plus folder names, and folder ids.
    pub move_targets:
        &'a HashMap<mail_core::models::AccountId, (Vec<String>, Vec<mail_core::models::FolderId>)>,
    /// Messages shown as selectable text, with their read-only editors.
    pub select_text: &'a HashMap<MessageId, cosmic::iced::widget::text_editor::Content>,
    /// The subject being selected, and its read-only editor.
    pub subject_select: Option<&'a (String, cosmic::iced::widget::text_editor::Content)>,
    /// Thumbnails of image attachments, by (message, attachment index).
    /// `None` when attachments show only icons.
    pub previews: Option<&'a HashMap<(MessageId, usize), crate::previews::Preview>>,
    /// Contact photos and sender logos.
    pub pictures: super::message_list::Pictures<'a>,
    /// The "Move to" folder list is open.
    pub move_menu: bool,
    /// The message whose own menu is open.
    pub message_menu: Option<MessageId>,
    /// Every collapsed message is listed (no "N older messages" fold).
    pub show_all: bool,
    /// Invitations answered in this session (or being answered: `None`).
    pub invite_answers: &'a HashMap<MessageId, Option<PartStat>>,
    /// Signed or encrypted messages: what checking them found.
    pub secure: &'a HashMap<MessageId, crate::app::Secure>,
    /// Messages shown dark or light against the setting, and the setting.
    pub dark_override: &'a HashMap<MessageId, bool>,
    pub dark_default: bool,
    /// What is typed in the chat view's reply bar.
    pub quick_reply: &'a str,
    /// The message whose link the pointer is on.
    pub on_link: Option<MessageId>,
}
use mail_core::compose::ReplyKind;

/// How a conversation is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Messages one under another, older ones collapsed.
    Stacked,
    /// Chat bubbles (Settings › Chat-style conversations).
    Chat,
    /// The selected message alone, picked from a conversation's replies
    /// in the message list.
    Single,
}

pub fn view<'a>(
    selected: Option<&'a MessageSummary>,
    role: Option<FolderRole>,
    conversation: &'a [MessageSummary],
    bodies: &'a HashMap<MessageId, BodyState>,
    expanded: &'a HashSet<MessageId>,
    html: Html<'a>,
    layout: Layout,
) -> Element<'a, Message> {
    let chat = layout == Layout::Chat;
    let spacing = cosmic::theme::spacing();

    let Some(head) = selected else {
        return widget::container(widget::text::body(fl!("select-message")))
            .center(Length::Fill)
            .into();
    };

    // The actions stay at the top while the conversation scrolls under
    // them, so Reply is at hand at the end of a long message.
    let bar = widget::container(actions(
        head,
        role,
        html.move_targets.get(&head.account_id),
        html.move_menu,
    ))
    .padding([
        spacing.space_s,
        spacing.space_l,
        spacing.space_xs,
        spacing.space_l,
    ]);
    let mut page = widget::column::with_capacity(conversation.len() + 1)
        .spacing(spacing.space_s)
        .padding([
            spacing.space_xs,
            spacing.space_l,
            spacing.space_l,
            spacing.space_l,
        ])
        .push(subject_line(
            head,
            if layout == Layout::Single {
                1
            } else {
                conversation.len()
            },
            html.subject_select,
        ));

    if layout == Layout::Single {
        page = page.push(message_panel(head, true, bodies.get(&head.id), html));
        return widget::column::with_capacity(2)
            .push(bar)
            .push(widget::scrollable(page).height(Length::Fill))
            .into();
    }

    let latest = conversation.last().map(|m| m.id);
    if chat && !conversation.is_empty() {
        for message in conversation {
            // "Show original" swaps the bubble for the full message.
            if expanded.contains(&message.id) {
                page = page.push(message_panel(message, false, bodies.get(&message.id), html));
            } else {
                page = page.push(chat_bubble(message, bodies.get(&message.id), html));
            }
        }
        // A reply bar under the conversation, as in chat apps.
        return widget::column::with_capacity(3)
            .push(bar)
            .push(widget::scrollable(page).height(Length::Fill))
            .push(reply_bar(html.quick_reply))
            .into();
    }
    // Collapsed messages are grouped into one card of compact rows; a long
    // run of them folds into an "N older messages" row until expanded.
    let mut run: Vec<&'a MessageSummary> = Vec::new();
    for message in conversation {
        let open = expanded.contains(&message.id) || Some(message.id) == latest;
        if !open {
            run.push(message);
            continue;
        }
        if !run.is_empty() {
            page = page.push(collapsed_group(&run, bodies, html));
            run.clear();
        }
        page = page.push(message_panel(
            message,
            Some(message.id) == latest,
            bodies.get(&message.id),
            html,
        ));
    }
    if !run.is_empty() {
        page = page.push(collapsed_group(&run, bodies, html));
    }
    if conversation.is_empty() {
        page = page.push(message_panel(head, true, bodies.get(&head.id), html));
    }

    widget::column::with_capacity(2)
        .push(bar)
        .push(widget::scrollable(page).height(Length::Fill))
        .into()
}

fn actions<'a>(
    head: &'a MessageSummary,
    role: Option<FolderRole>,
    targets: Option<&'a (Vec<String>, Vec<mail_core::models::FolderId>)>,
    menu_open: bool,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let id = head.id;
    let tool = |name: &'static str, tip: String, msg: Message| {
        widget::button::icon(icon::from_name(name))
            .tooltip(tip)
            .on_press(msg)
    };

    // Two groups that wrap onto separate lines when the pane is narrow,
    // so no button is ever cut off.
    let nav = widget::row::with_capacity(7)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center)
        .push(tool(
            "window-close-symbolic",
            fl!("close"),
            Message::CloseReader,
        ))
        .push(tool(
            "go-previous-symbolic",
            fl!("previous"),
            Message::Step(-1),
        ))
        .push(tool("go-next-symbolic", fl!("next"), Message::Step(1)))
        .push(widget::space::horizontal().width(Length::Fixed(12.0)))
        .push(
            widget::button::standard(fl!("reply"))
                .leading_icon(icon::from_name("mail-reply-symbolic"))
                .on_press(Message::Compose(ComposeKind::Reply(id, ReplyKind::Sender))),
        )
        .push(tool(
            "mail-reply-all-symbolic",
            fl!("reply-all"),
            Message::Compose(ComposeKind::Reply(id, ReplyKind::All)),
        ))
        .push(tool(
            "mail-forward-symbolic",
            fl!("forward"),
            Message::Compose(ComposeKind::Forward(id)),
        ));
    let mut row = widget::row::with_capacity(8)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center);

    if role == Some(FolderRole::Trash) || role == Some(FolderRole::Junk) {
        row = row.push(tool(
            "mail-folder-inbox-symbolic",
            if role == Some(FolderRole::Junk) {
                fl!("not-junk")
            } else {
                fl!("move-to-inbox")
            },
            Message::Move(id, Destination::Inbox),
        ));
    }
    if role != Some(FolderRole::Archive) {
        row = row.push(tool(
            "mail-archive-symbolic",
            fl!("archive"),
            Message::Move(id, Destination::Archive),
        ));
    }
    if role != Some(FolderRole::Junk) {
        row = row.push(tool(
            "mail-mark-junk-symbolic",
            fl!("junk"),
            Message::Move(id, Destination::Junk),
        ));
    }
    if let Some((names, ids)) = targets {
        // An icon that opens the folder list, like the other tools; a
        // dropdown with its text label got squeezed in narrow panes.
        let button = widget::button::icon(icon::from_name("folder-symbolic"))
            .tooltip(fl!("move-to"))
            .selected(menu_open)
            .on_press(Message::ToggleMoveMenu);
        let mut popover = widget::popover(button)
            .position(widget::popover::Position::Bottom)
            .on_close(Message::CloseMoveMenu);
        if menu_open {
            // names[0] is the "Move to…" heading.
            let items = names.iter().skip(1).zip(ids.iter()).map(|(name, folder)| {
                widget::button::custom(
                    widget::text::body(name.as_str())
                        .wrapping(cosmic::iced::widget::text::Wrapping::None),
                )
                .class(cosmic::theme::Button::MenuItem)
                .width(Length::Fill)
                .padding([spacing.space_xxs, spacing.space_s])
                .on_press(Message::MoveTo(id, *folder))
                .into()
            });
            popover = popover.popup(
                widget::container(
                    widget::scrollable(widget::column::with_children(items).width(Length::Fill))
                        .height(Length::Shrink),
                )
                .width(Length::Fixed(220.0))
                .max_height(360.0)
                .padding(spacing.space_xxs)
                .class(cosmic::theme::Container::Dropdown),
            );
        }
        row = row.push(popover);
    }
    let delete_tip = if role == Some(FolderRole::Trash) {
        fl!("delete-forever")
    } else {
        fl!("delete")
    };
    row = row.push(tool("user-trash-symbolic", delete_tip, Message::Delete(id)));
    row = row.push(if head.unread {
        tool(
            "mail-read-symbolic",
            fl!("mark-read"),
            Message::SetUnread(id, false),
        )
    } else {
        tool(
            "mail-unread-symbolic",
            fl!("mark-unread"),
            Message::SetUnread(id, true),
        )
    });
    row = row.push(tool(
        if head.flagged {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        },
        if head.flagged {
            fl!("unflag")
        } else {
            fl!("flag")
        },
        Message::SetFlagged(id, !head.flagged),
    ));
    widget::flex_row(vec![nav.into(), row.into()])
        .row_spacing(spacing.space_xxs)
        .column_spacing(spacing.space_s)
        .align_items(Alignment::Center)
        .justify_content(cosmic::widget::JustifyContent::SPACE_BETWEEN)
        .width(Length::Fill)
        .into()
}

/// Read-only text being selected: looks like the text it stands in for
/// (no field border or fill), with a soft accent highlight.
pub(super) fn selectable_style(
    theme: &cosmic::Theme,
    _status: cosmic::iced::widget::text_editor::Status,
) -> cosmic::iced::widget::text_editor::Style {
    let cosmic = theme.cosmic();
    let on: cosmic::iced::Color = cosmic.background(theme.transparent).component.on.into();
    let accent: cosmic::iced::Color = cosmic.accent.base.into();
    cosmic::iced::widget::text_editor::Style {
        background: cosmic::iced::Color::TRANSPARENT.into(),
        border: cosmic::iced::Border::default(),
        placeholder: cosmic::iced::Color { a: 0.55, ..on },
        value: on,
        selection: cosmic::iced::Color { a: 0.35, ..accent },
    }
}

/// The conversation's subject. Dragging across it or right-clicking it
/// turns it into selectable text.
fn subject_line<'a>(
    head: &'a MessageSummary,
    count: usize,
    selecting: Option<&'a (String, cosmic::iced::widget::text_editor::Content)>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let subject_text: Element<'a, Message> = match selecting {
        Some((subject, editor)) if *subject == head.subject => widget::row::with_capacity(2)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(
                cosmic::iced::widget::text_editor(editor)
                    .on_action(Message::SubjectAction)
                    .size(20.0)
                    .font(cosmic::font::semibold())
                    .padding(0)
                    .class(cosmic::theme::iced::TextEditor::Custom(Box::new(
                        selectable_style,
                    ))),
            )
            .push(widget::button::standard(fl!("done")).on_press(Message::SubjectDone))
            .width(Length::Fill)
            .into(),
        _ if head.subject.is_empty() => widget::text::title4(fl!("no-subject"))
            .width(Length::Fill)
            .into(),
        _ => cosmic::iced::widget::mouse_area(
            widget::text::title4(head.subject.as_str()).width(Length::Fill),
        )
        .on_move(Message::SubjectHover)
        .on_press(Message::SubjectPress(head.subject.clone()))
        .on_exit(Message::SubjectLeave)
        .on_right_press(Message::SelectSubject(head.subject.clone()))
        .interaction(cosmic::iced::mouse::Interaction::Text)
        .into(),
    };
    let mut row = widget::row::with_capacity(2)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(subject_text);
    if count > 1 {
        row = row.push(widget::text::caption(fl!(
            "conversation-count",
            count = count
        )));
    }
    row.into()
}

/// An open message: sender header, then its body.
fn message_panel<'a>(
    m: &'a MessageSummary,
    latest: bool,
    body: Option<&'a BodyState>,
    html: Html<'a>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let date = m
        .date
        .with_timezone(&Local)
        .format("%a %b %-d %Y, %H:%M")
        .to_string();
    let can_unsubscribe = matches!(body, Some(BodyState::Loaded(b, ..)) if b.unsubscribe.is_some());
    let reply_to = match body {
        Some(BodyState::Loaded(b, ..)) => b.reply_to.as_slice(),
        _ => &[],
    };
    let top = sender_header(m, &date, html, can_unsubscribe, reply_to);
    let top: Element<'a, Message> = if latest {
        top
    } else {
        // Clicking the header collapses the message again. A mouse area,
        // not a button: the header holds buttons of its own, and nested
        // in another button their text and the plain text lost colour.
        cosmic::iced::widget::mouse_area(top)
            .on_press(Message::ToggleExpand(m.id))
            .interaction(cosmic::iced::mouse::Interaction::Pointer)
            .into()
    };
    let invite = match body {
        Some(BodyState::Loaded(b, ..)) => b.invite.as_ref(),
        _ => None,
    };
    widget::container(
        widget::column::with_capacity(4)
            .spacing(spacing.space_xs)
            .push(top)
            .push(widget::divider::horizontal::default())
            .push_maybe(
                html.secure
                    .get(&m.id)
                    .map(|s| security_banner(s, &m.from.email)),
            )
            .push_maybe(invite.map(|i| invite_card(m.id, i.as_ref(), html)))
            .push(body_view(m.id, &m.from.email, body, html)),
    )
    .padding(spacing.space_s)
    .width(Length::Fill)
    .class(cosmic::theme::Container::Card)
    .into()
}

/// Runs longer than this fold, keeping the first and the last two.
const FOLD_AFTER: usize = 4;

/// Consecutive collapsed messages as one card of compact rows.
fn collapsed_group<'a>(
    run: &[&'a MessageSummary],
    bodies: &'a HashMap<MessageId, BodyState>,
    ctx: Html<'a>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let mut rows: Vec<Element<'a, Message>> = Vec::with_capacity(run.len() * 2);
    let fold = !ctx.show_all && run.len() > FOLD_AFTER;
    let push = |rows: &mut Vec<Element<'a, Message>>, row: Element<'a, Message>| {
        if !rows.is_empty() {
            rows.push(widget::divider::horizontal::light().into());
        }
        rows.push(row);
    };
    for (i, m) in run.iter().enumerate() {
        let hidden = fold && i >= 1 && i < run.len() - 2;
        if hidden {
            if i == 1 {
                let count = run.len() - 3;
                let pill = widget::container(widget::text::caption_heading(fl!(
                    "older-messages",
                    count = count
                )))
                .padding([2, spacing.space_s])
                .class(cosmic::theme::Container::Secondary);
                push(
                    &mut rows,
                    widget::button::custom(
                        widget::row::with_capacity(3)
                            .align_y(Alignment::Center)
                            .spacing(spacing.space_s)
                            .push(widget::divider::horizontal::default().width(Length::Fill))
                            .push(pill)
                            .push(widget::divider::horizontal::default().width(Length::Fill)),
                    )
                    .class(cosmic::theme::Button::Transparent)
                    .padding([spacing.space_xxs, spacing.space_s])
                    .width(Length::Fill)
                    .on_press(Message::ShowAllMessages)
                    .into(),
                );
            }
            continue;
        }
        push(&mut rows, collapsed_row(m, bodies.get(&m.id), ctx));
    }
    widget::container(widget::column::with_children(rows))
        .padding([spacing.space_xxxs, 0])
        .width(Length::Fill)
        .class(cosmic::theme::Container::Card)
        .into()
}

/// One collapsed message: avatar, sender, date and a one-line preview.
fn collapsed_row<'a>(
    m: &'a MessageSummary,
    body: Option<&'a BodyState>,
    ctx: Html<'a>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let local = m.date.with_timezone(&Local);
    let date = if local.format("%Y").to_string() == Local::now().format("%Y").to_string() {
        local.format("%b %-d, %H:%M").to_string()
    } else {
        local.format("%b %-d %Y").to_string()
    };
    let preview = match body {
        Some(BodyState::Loaded(body, ..)) => {
            mail_core::parse::preview(&mail_core::parse::strip_quoted(&body.text))
        }
        _ => m.preview.clone(),
    };
    let preview: String = {
        let flat = preview.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut cut: String = flat.chars().take(160).collect();
        if flat.chars().count() > 160 {
            cut.push('…');
        }
        cut
    };
    let me = ctx
        .me
        .iter()
        .any(|me| me.eq_ignore_ascii_case(&m.from.email));
    let name = if me {
        fl!("me")
    } else {
        m.from.display().into_owned()
    };
    let sender = if m.unread {
        widget::text::heading(name)
    } else {
        widget::text::body(name)
    }
    .wrapping(cosmic::iced::widget::text::Wrapping::None);
    let mut top = widget::row::with_capacity(4)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(sender);
    if m.has_attachments {
        top = top.push(icon::from_name("mail-attachment-symbolic").size(14));
    }
    let top = top
        .push(widget::space::horizontal())
        .push(widget::text::caption(date));
    let mut text = widget::column::with_capacity(2).spacing(2).push(top);
    if !preview.is_empty() {
        text = text.push(
            widget::container(
                widget::text::caption(preview).wrapping(cosmic::iced::widget::text::Wrapping::None),
            )
            .width(Length::Fill)
            .clip(true),
        );
    }
    let content = widget::row::with_capacity(2)
        .spacing(spacing.space_s)
        .align_y(Alignment::Center)
        .push(super::message_list::sender_avatar(
            ctx.pictures,
            &m.from.display(),
            &m.from.email,
        ))
        .push(text.width(Length::Fill));
    widget::button::custom(content)
        .on_press(Message::ToggleExpand(m.id))
        .class(cosmic::theme::Button::MenuItem)
        .padding([spacing.space_xs, spacing.space_s])
        .width(Length::Fill)
        .into()
}

/// Avatar, sender, address and a short "to me, Ada and 3 others" line that
/// expands into the full To and Cc lists, and where replies go when the
/// sender asked for another address (`reply_to`).
fn sender_header<'a>(
    m: &'a MessageSummary,
    date: &str,
    ctx: Html<'a>,
    can_unsubscribe: bool,
    reply_to: &'a [Address],
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let is_me = |a: &Address| ctx.me.iter().any(|me| me.eq_ignore_ascii_case(&a.email));
    let name = |a: &Address| {
        if is_me(a) {
            fl!("me")
        } else {
            a.display().into_owned()
        }
    };

    // The name on one line, cut off at its own edge so it never runs under
    // the date; Unsubscribe sits on the recipients line below.
    let top = widget::row::with_capacity(3)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(
            widget::container(
                widget::text::heading(m.from.display())
                    .wrapping(cosmic::iced::widget::text::Wrapping::None),
            )
            .width(Length::Fill)
            .clip(true),
        )
        .push(
            widget::text::caption(date.to_owned())
                .wrapping(cosmic::iced::widget::text::Wrapping::None),
        )
        .push(message_menu(m.id, ctx));
    let mut unsubscribe = can_unsubscribe
        .then(|| widget::button::text(fl!("unsubscribe")).on_press(Message::AskUnsubscribe(m.id)));

    let everyone: Vec<&Address> = m.to.iter().chain(&m.cc).collect();
    let open = ctx.recipients_open.contains(&m.id);
    let mut details = widget::column::with_capacity(3).spacing(2).push(top);
    if m.from.name.as_deref().is_some_and(|n| !n.is_empty()) {
        // Click to copy; the "Address copied" notice says what happened.
        details = details.push(
            widget::button::custom(widget::text::caption(m.from.shown_email()))
                .class(cosmic::theme::Button::Text)
                .padding(0)
                .on_press(Message::CopyAddress(m.from.email.clone())),
        );
    }

    if !everyone.is_empty() {
        // Me first, then the others in order.
        let mut names: Vec<String> = everyone
            .iter()
            .filter(|a| is_me(a))
            .map(|a| name(a))
            .take(1)
            .collect();
        names.extend(everyone.iter().filter(|a| !is_me(a)).map(|a| name(a)));
        const SHOWN: usize = 3;
        let summary = if names.len() <= SHOWN {
            fl!("to-list", names = names.join(", "))
        } else {
            let more = (names.len() - SHOWN) as i64;
            fl!(
                "to-list-more",
                names = names[..SHOWN].join(", "),
                count = more
            )
        };
        let toggle = widget::button::text(if open {
            fl!("hide-details")
        } else {
            fl!("details")
        })
        .on_press(Message::ToggleRecipients(m.id));
        details = details.push(
            widget::row::with_capacity(4)
                .spacing(spacing.space_xxs)
                .align_y(Alignment::Center)
                // The names wrap in their own space; the buttons keep
                // theirs, so "Hide details" is never squeezed onto two lines.
                .push(
                    widget::text::caption(summary)
                        .wrapping(cosmic::iced::widget::text::Wrapping::WordOrGlyph)
                        .width(Length::Fill),
                )
                .push(toggle)
                .push_maybe(unsubscribe.take()),
        );
        if open {
            // Each address copies itself when clicked; the icon at the end
            // copies the whole line.
            // To and Cc line up; "Reply to" takes the room it needs.
            let list = |label: String,
                        label_width: Length,
                        people: &'a [Address]|
             -> Option<Element<'a, Message>> {
                if people.is_empty() {
                    return None;
                }
                let chips: Vec<Element<'a, Message>> = people
                    .iter()
                    .map(|a| {
                        let text = match a.name.as_deref().filter(|n| !n.is_empty()) {
                            Some(n) => format!("{n} <{}>", a.shown_email()),
                            None => a.shown_email().into_owned(),
                        };
                        // No tooltip: it covered the addresses below. The
                        // "Address copied" notice says what a click did.
                        widget::button::custom(widget::text::caption(text))
                            .class(cosmic::theme::Button::Text)
                            .padding([0, spacing.space_xxxs])
                            .on_press(Message::CopyAddress(a.email.clone()))
                            .into()
                    })
                    .collect();
                let all = people
                    .iter()
                    .map(|a| match a.name.as_deref().filter(|n| !n.is_empty()) {
                        Some(n) => format!("{n} <{}>", a.email),
                        None => a.email.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                Some(
                    widget::row::with_capacity(3)
                        .spacing(spacing.space_xs)
                        .align_y(Alignment::Start)
                        .push(widget::text::caption_heading(label).width(label_width))
                        .push(
                            widget::flex_row(chips)
                                .row_spacing(0)
                                .column_spacing(spacing.space_xxxs)
                                .width(Length::Fill),
                        )
                        .push(
                            widget::button::icon(icon::from_name("edit-copy-symbolic"))
                                .extra_small()
                                .tooltip(fl!("copy-all-addresses"))
                                .on_press(Message::CopyAddress(all)),
                        )
                        .into(),
                )
            };
            if let Some(to) = list(fl!("reply-to"), Length::Shrink, reply_to) {
                details = details.push(to);
            }
            if let Some(to) = list(fl!("to"), Length::Fixed(28.0), &m.to) {
                details = details.push(to);
            }
            if let Some(cc) = list(fl!("cc"), Length::Fixed(28.0), &m.cc) {
                details = details.push(cc);
            }
        }
    }
    // No recipients line to share: Unsubscribe gets its own.
    if let Some(unsubscribe) = unsubscribe {
        details = details.push(unsubscribe);
    }

    widget::row::with_capacity(2)
        .spacing(spacing.space_s)
        .align_y(Alignment::Start)
        .push(super::message_list::sender_avatar(
            ctx.pictures,
            &m.from.display(),
            &m.from.email,
        ))
        .push(details.width(Length::Fill))
        .into()
}

/// The "⋮" of one message and its menu: what the bar at the top does for
/// the newest message or all of them, for this one.
fn message_menu<'a>(id: MessageId, ctx: Html<'a>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let open = ctx.message_menu == Some(id);
    let button = widget::button::icon(icon::from_name("view-more-symbolic"))
        .extra_small()
        .tooltip(fl!("message-menu"))
        .selected(open)
        .on_press(Message::ShowMessageMenu((!open).then_some(id)));
    let popover = widget::popover(button)
        .position(widget::popover::Position::Bottom)
        .on_close(Message::ShowMessageMenu(None));
    if !open {
        return popover.into();
    }
    let item = |label: String, message: Message| {
        widget::button::custom(
            widget::text::body(label).wrapping(cosmic::iced::widget::text::Wrapping::None),
        )
        .class(cosmic::theme::Button::MenuItem)
        .width(Length::Fill)
        .padding([spacing.space_xxs, spacing.space_s])
        .on_press(Message::PickFromMenu(Box::new(message)))
    };
    let reply = |how| Message::ComposeFrom(ComposeKind::Reply(id, how));
    let unread = if ctx.in_thread {
        fl!("mark-unread-from-here")
    } else {
        fl!("mark-unread")
    };
    let menu = widget::column::with_capacity(8)
        .push(item(fl!("reply"), reply(ReplyKind::Sender)))
        .push(item(fl!("reply-all"), reply(ReplyKind::All)))
        .push(item(
            fl!("forward"),
            Message::ComposeFrom(ComposeKind::Forward(id)),
        ))
        .push(widget::divider::horizontal::light())
        .push(item(unread, Message::UnreadFromHere(id)))
        .push(item(
            fl!("rule-from-message"),
            Message::Rule(crate::app::RuleMsg::FromMessage(id)),
        ))
        .push(widget::divider::horizontal::light())
        .push(item(
            fl!("print"),
            Message::MakePdf(id, crate::app::PdfFor::Print),
        ))
        .push(item(fl!("show-source"), Message::ShowSource(id)));
    popover
        .popup(
            widget::container(menu)
                .width(Length::Fixed(240.0))
                .padding(spacing.space_xxs)
                .class(cosmic::theme::Container::Dropdown),
        )
        .into()
}

/// A message's text with a "•••" where the quoted part starts, which
/// opens and closes it below.
fn with_quote_switch<'a>(
    id: MessageId,
    all: &'a [Block],
    reply: &'a [Block],
    hide: bool,
) -> Element<'a, Message> {
    let before = match quote_start(all, reply) {
        // Answered below the quote: under the answer while that is hidden.
        0 if hide => reply.len(),
        start => start,
    };
    let after = if hide { reply } else { all };
    let switch = widget::tooltip(
        widget::button::custom(icon::from_name("view-more-horizontal-symbolic").size(16))
            .class(cosmic::theme::Button::Standard)
            .padding([0, 8])
            .on_press(Message::ToggleQuoted(id)),
        widget::text::caption(if hide {
            fl!("show-quoted")
        } else {
            fl!("hide-quoted")
        }),
        widget::tooltip::Position::Bottom,
    );
    let mut column = widget::column::with_capacity(3).spacing(cosmic::theme::spacing().space_s);
    if before > 0 {
        column = column.push(super::document_view::view(&reply[..before]));
    }
    column = column.push(switch);
    if after.len() > before {
        column = column.push(super::document_view::view(&after[before..]));
    }
    column.into()
}

/// How many blocks come before the first quoted one.
fn quote_start(all: &[Block], reply: &[Block]) -> usize {
    all.iter().zip(reply).take_while(|(a, b)| a == b).count()
}

fn body_view<'a>(
    id: MessageId,
    sender: &'a str,
    body: Option<&'a BodyState>,
    html: Html<'a>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    match body {
        None | Some(BodyState::Loading) => widget::text::body(fl!("loading")).into(),
        Some(BodyState::Failed(e)) => widget::warning(e.as_str()).into(),
        Some(BodyState::Loaded(body, all_blocks, reply_only)) => {
            // Quoted history starts hidden in a conversation (the earlier
            // messages are right above) and shown in a lone reply; the
            // button switches either way.
            let hide_quoted = html.in_thread != html.show_quoted.contains(&id);
            // In a drawn page the switch is part of it.
            let blocks = || match reply_only {
                Some(reply) => with_quote_switch(id, all_blocks, reply, hide_quoted),
                None => super::document_view::view(all_blocks),
            };
            let rendered = match (&body.html, html.simple.contains(&id), html.pages.get(&id)) {
                // An honest fallback: the simple view here, and the
                // browser for the original.
                (Some(_), false, Some(PageState::Failed(e))) => Some(
                    widget::column::with_capacity(3)
                        .spacing(spacing.space_s)
                        .push(widget::warning(fl!("render-failed", error = e.as_str())))
                        .push(html_view::toolbar(vec![html_view::tool(
                            "web-browser-symbolic",
                            fl!("open-in-browser"),
                            Message::OpenInBrowser(id),
                        )]))
                        .push(blocks())
                        .into(),
                ),
                (Some(_), false, Some(state)) => {
                    let dark = html
                        .dark_override
                        .get(&id)
                        .copied()
                        .unwrap_or(html.dark_default);
                    let mut tools = vec![html_view::tool(
                        if dark {
                            "weather-clear-symbolic"
                        } else {
                            "weather-clear-night-symbolic"
                        },
                        if dark {
                            fl!("show-light")
                        } else {
                            fl!("show-dark")
                        },
                        Message::ToggleMessageTheme(id),
                    )];
                    tools.extend(text_tools(id));
                    Some(html_view::view(
                        id,
                        state,
                        html.remote_allowed.contains(&id),
                        html.sheet_width,
                        sender,
                        html_view::Shown {
                            fit_width: html.fit_width.contains(&id),
                            on_link: html.on_link == Some(id),
                            offer_trust: html.offer_trust,
                        },
                        tools,
                    ))
                }
                (Some(_), false, None) => Some(widget::text::body(fl!("rendering")).into()),
                _ => None,
            };
            let content: Element<'a, Message> = match rendered {
                Some(element) => element,
                None => {
                    let mut tools = Vec::with_capacity(3);
                    if body.html.is_some() {
                        tools.push(html_view::tool(
                            "text-html-symbolic",
                            fl!("original-view"),
                            Message::ToggleSimpleView(id),
                        ));
                        tools.push(html_view::tool(
                            "web-browser-symbolic",
                            fl!("open-in-browser"),
                            Message::OpenInBrowser(id),
                        ));
                    }
                    tools.extend(text_tools(id));
                    // Dragging or right-clicking the text makes it selectable.
                    let text = cosmic::iced::widget::mouse_area(blocks())
                        .on_move(move |p| Message::PageHover(id, p))
                        .on_press(Message::PageClick(id))
                        .on_release(Message::PageRelease(id))
                        .on_exit(Message::PageLeave(id))
                        .on_right_press(Message::SelectText(id));
                    widget::column::with_capacity(2)
                        .spacing(spacing.space_xxs)
                        .push(html_view::toolbar(tools))
                        .push(text)
                        .into()
                }
            };
            // Selectable text replaces the rendered view while active.
            let content: Element<'a, Message> = match html.select_text.get(&id) {
                Some(editor) => widget::column::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(
                        widget::row::with_capacity(3)
                            .spacing(spacing.space_xs)
                            .align_y(Alignment::Center)
                            .push(
                                widget::text::caption(fl!("select-text-hint")).width(Length::Fill),
                            )
                            .push(
                                widget::button::text(fl!("copy-all"))
                                    .on_press(Message::CopyText(id)),
                            )
                            .push(
                                widget::button::standard(fl!("done"))
                                    .on_press(Message::ToggleSelectText(id)),
                            ),
                    )
                    .push(
                        widget::container(
                            cosmic::iced::widget::text_editor(editor)
                                .on_action(move |action| Message::SelectTextAction(id, action))
                                .padding(spacing.space_s)
                                .class(cosmic::theme::iced::TextEditor::Custom(Box::new(
                                    selectable_style,
                                ))),
                        )
                        .class(cosmic::theme::Container::Card),
                    )
                    .into(),
                None => content,
            };
            let mut col = widget::column::with_capacity(3)
                .spacing(spacing.space_m)
                .push(content);
            if !body.attachments.is_empty() {
                col = col.push(widget::text::heading(fl!("attachments")));
                let cards: Vec<Element<'a, Message>> = body
                    .attachments
                    .iter()
                    .enumerate()
                    .map(|(i, a)| attachment_card(id, i, a, html.previews.map(|p| p.get(&(id, i)))))
                    .collect();
                col = col.push(
                    widget::flex_row(cards)
                        .row_spacing(spacing.space_xs)
                        .column_spacing(spacing.space_xs),
                );
            }
            col.into()
        }
    }
}

fn human_size(bytes: usize) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

/// A message as a chat bubble: mine on the right, others on the left, with
/// quoted history left out.
fn chat_bubble<'a>(
    m: &'a MessageSummary,
    body: Option<&'a BodyState>,
    ctx: Html<'a>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let mine = ctx
        .me
        .iter()
        .any(|me| me.eq_ignore_ascii_case(&m.from.email));
    let text = match body {
        Some(BodyState::Loaded(body, ..)) => {
            let fresh = chat_text(&mail_core::parse::strip_quoted(&body.text));
            let fresh = if fresh.is_empty() {
                body.text.trim().to_owned()
            } else {
                fresh
            };
            // Long messages (build reports) are cut; "Show original" has all.
            if fresh.chars().count() > 600 {
                fresh.chars().take(600).collect::<String>() + "…"
            } else {
                fresh
            }
        }
        Some(BodyState::Loading) | None => m.preview.clone(),
        Some(BodyState::Failed(_)) => m.preview.clone(),
    };
    let text = if !text.trim().is_empty() {
        text
    } else if matches!(body, Some(BodyState::Loading) | None) {
        fl!("loading")
    } else {
        String::new()
    };
    let time = m
        .date
        .with_timezone(&Local)
        .format("%a %b %-d, %H:%M")
        .to_string();

    let mut inner = widget::column::with_capacity(4).spacing(spacing.space_xxs);
    if !mine {
        inner = inner.push(widget::text::caption_heading(m.from.display()));
    }
    inner = inner
        .push(widget::text::body(text).wrapping(cosmic::iced::widget::text::Wrapping::WordOrGlyph))
        .push(
            widget::row::with_capacity(4)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .push(
                    widget::text::caption(time)
                        .wrapping(cosmic::iced::widget::text::Wrapping::None),
                )
                .push(widget::space::horizontal())
                .push(
                    widget::button::link(fl!("show-original"))
                        .on_press(Message::ToggleExpand(m.id)),
                )
                .push(message_menu(m.id, ctx)),
        );

    let bubble = widget::container(inner)
        .padding([spacing.space_xs, spacing.space_s])
        .width(Length::FillPortion(5))
        .max_width(640.0)
        .class(cosmic::theme::Container::custom(
            move |theme: &cosmic::Theme| {
                let cosmic = theme.cosmic();
                let component = &cosmic.background(theme.transparent).component;
                let background: cosmic::iced::Color = if mine {
                    let mut c: cosmic::iced::Color = cosmic.accent.base.into();
                    c.a = 0.18;
                    c
                } else {
                    component.base.into()
                };
                cosmic::iced::widget::container::Style {
                    background: Some(background.into()),
                    text_color: Some(component.on.into()),
                    border: cosmic::iced::Border {
                        radius: 14.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            },
        ));

    let mut row = widget::row::with_capacity(3)
        .spacing(spacing.space_xs)
        .align_y(Alignment::End);
    // The bubble takes most of the row; the gap shows whose message it is.
    let gap = widget::Space::new().width(Length::FillPortion(1));
    if mine {
        row = row.push(gap).push(bubble);
    } else {
        row = row
            .push(super::message_list::sender_avatar(
                ctx.pictures,
                &m.from.display(),
                &m.from.email,
            ))
            .push(bubble)
            .push(gap);
    }
    row.width(Length::Fill).into()
}

/// Tidies a message's text for a chat bubble: drops `<https://…>` link
/// annotations that HTML-to-text conversion leaves, and runs of blank lines.
fn chat_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<http") {
        out.push_str(&rest[..start]);
        match rest[start..].find('>') {
            Some(end) => rest = &rest[start + end + 1..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    let mut lines: Vec<&str> = Vec::new();
    for line in out.lines().map(str::trim_end) {
        if line.trim().is_empty() && lines.last().is_none_or(|l| l.trim().is_empty()) {
            continue;
        }
        lines.push(line);
    }
    lines.join("\n").trim().to_owned()
}

/// Where an attachment is written to be opened or dragged out: a folder
/// per message keeps names from clashing.
pub fn attachment_path(id: MessageId, name: &str) -> std::path::PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("postnova")
        .join("attachments")
        .join(id.to_string())
        .join(mail_core::parse::safe_file_name(name))
}

/// A file dragged out of the reader, offered as a `text/uri-list`.
#[derive(Debug, Clone)]
pub struct FileDrag(String);

impl FileDrag {
    pub fn new(path: &std::path::Path) -> Self {
        // Each byte that is not plainly safe in a URI is %-escaped.
        let mut uri = String::from("file://");
        for b in path.to_string_lossy().bytes() {
            if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
                uri.push(b as char);
            } else {
                uri.push_str(&format!("%{b:02X}"));
            }
        }
        uri.push_str("\r\n");
        Self(uri)
    }
}

impl cosmic::iced::clipboard::mime::AsMimeTypes for FileDrag {
    fn available(&self) -> std::borrow::Cow<'static, [String]> {
        std::borrow::Cow::Owned(vec!["text/uri-list".to_owned()])
    }

    fn as_bytes(&self, mime_type: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
        (mime_type == "text/uri-list").then(|| std::borrow::Cow::Owned(self.0.clone().into_bytes()))
    }
}

/// An attachment: thumbnail for images, name, size, Open and Save. It can
/// be dragged out to a folder or another app.
/// About as many characters of a file name as fit on a card's line.
const CARD_NAME_CHARS: usize = 26;

/// `name` in at most `max` characters: when longer, its start and its end
/// (with the extension) around an ellipsis.
fn short_name(name: &str, max: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max {
        return name.to_owned();
    }
    let tail = (max / 2).max(4);
    let head = max.saturating_sub(tail + 1);
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

/// What kind of file it is, for people: its extension in capitals (CSV,
/// PDF, DOCX), else its MIME type. Many senders give every file the
/// generic application/octet-stream, which says nothing.
fn file_kind(mime: &str, name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && (1..=5).contains(&ext.len())
                && ext.chars().all(char::is_alphanumeric) =>
        {
            ext.to_uppercase()
        }
        _ => mime.to_owned(),
    }
}

fn attachment_card<'a>(
    id: MessageId,
    index: usize,
    a: &'a mail_core::models::Attachment,
    // `None` when previews are off; `Some(None)` before one is made.
    preview: Option<Option<&'a crate::previews::Preview>>,
) -> Element<'a, Message> {
    use crate::previews::{self, Preview};
    let previews_on = preview.is_some();
    let preview = preview.flatten();
    let kind = previews::icon_name(&a.mime_type, &a.name);
    let spacing = cosmic::theme::spacing();
    let mut column = widget::column::with_capacity(3)
        .spacing(spacing.space_xxs)
        .width(Length::Fixed(220.0));
    match preview {
        Some(Preview::Image(handle)) => {
            column = column.push(
                widget::container(
                    widget::image(handle.clone()).content_fit(cosmic::iced::ContentFit::Cover),
                )
                .height(Length::Fixed(120.0))
                .width(Length::Fill)
                .clip(true),
            );
        }
        // Other files, and pictures not (yet) shown: the icon of their
        // kind, in a tile as tall as a picture so cards line up.
        None => {
            column = column.push(
                widget::container(icon::from_name(kind).size(48))
                    .center(Length::Fill)
                    .height(Length::Fixed(120.0))
                    .class(cosmic::theme::Container::Secondary),
            );
        }
    }
    column = column
        .push(
            widget::row::with_capacity(2)
                .spacing(spacing.space_xxs)
                .align_y(Alignment::Center)
                .push(icon::from_name(kind).size(16))
                .push(
                    // One line, shortened in the middle so the end and
                    // the extension show; the whole name on hover.
                    widget::tooltip(
                        widget::text::body(short_name(&a.name, CARD_NAME_CHARS))
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                        widget::text::caption(a.name.as_str()),
                        widget::tooltip::Position::Top,
                    ),
                ),
        )
        .push(widget::text::caption(format!(
            "{} · {}",
            human_size(a.size),
            file_kind(&a.mime_type, &a.name)
        )))
        .push({
            // The buttons go on as many lines as the card's width needs:
            // in one row, the last was cut off ("Prev…"), more so in
            // languages with longer words.
            let mut buttons: Vec<Element<'a, Message>> = vec![
                widget::button::standard(fl!("open"))
                    .on_press(Message::OpenAttachment(id, index))
                    .into(),
                widget::button::text(fl!("save-as"))
                    .on_press(Message::SaveAttachment(id, index))
                    .into(),
            ];
            if previews_on
                && preview.is_none()
                && previews::is_pdf(&a.mime_type, &a.name)
                && a.size <= previews::MAX_PDF_BYTES
                && previews::pdf_available()
            {
                buttons.push(
                    widget::button::text(fl!("preview"))
                        .on_press(Message::PreviewPdf(id, index))
                        .into(),
                );
            }
            if mail_core::crypto::is_key_attachment(&a.name, &a.mime_type) {
                buttons.push(
                    widget::button::text(fl!("import-key-attachment"))
                        .on_press(Message::ImportKeyAttachment(id, index))
                        .into(),
                );
            }
            widget::flex_row(buttons)
                .row_spacing(spacing.space_xxs)
                .column_spacing(spacing.space_xxs)
        });
    let card = widget::container(column)
        .padding(spacing.space_xs)
        .class(cosmic::theme::Container::Card);
    let path = attachment_path(id, &a.name);
    let drag = FileDrag::new(&path);
    widget::dnd_source::<Message, FileDrag>(card)
        .drag_content(move || drag.clone())
        .drag_icon(|offset| {
            (
                icon::from_name("mail-attachment-symbolic").size(32).into(),
                cosmic::iced::advanced::widget::tree::State::None,
                offset,
            )
        })
        // The file is written as the drag starts, before it can be dropped.
        .on_start(Some(Message::DragAttachment(id, index, path)))
        .into()
}

/// Select-text and Copy-all buttons for a message's tool row.
fn text_tools<'a>(id: MessageId) -> Vec<Element<'a, Message>> {
    vec![
        html_view::tool(
            "edit-select-all-symbolic",
            fl!("select-text"),
            Message::ToggleSelectText(id),
        ),
        html_view::tool("edit-copy-symbolic", fl!("copy-all"), Message::CopyText(id)),
        html_view::tool(
            "document-print-symbolic",
            fl!("print"),
            Message::MakePdf(id, crate::app::PdfFor::Print),
        ),
    ]
}

/// The chat view's reply bar: a rounded field and a send button; Enter
/// sends to everyone in the conversation.
fn reply_bar(text: &str) -> Element<'_, Message> {
    let spacing = cosmic::theme::spacing();
    let ready = !text.trim().is_empty();
    let field = widget::container(
        widget::text_input(fl!("reply-placeholder"), text)
            .on_input(Message::QuickReplyEdit)
            .on_submit(|_| Message::QuickReplySend)
            .style(cosmic::theme::TextInput::Inline)
            .width(Length::Fill),
    )
    .padding([spacing.space_xxxs, spacing.space_s])
    .width(Length::Fill)
    .class(cosmic::theme::Container::custom(|theme| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(theme.transparent).component;
        cosmic::iced::widget::container::Style {
            background: Some(cosmic::iced::Color::from(component.base).into()),
            border: cosmic::iced::Border {
                radius: 999.0.into(),
                width: 1.0,
                color: cosmic.background(theme.transparent).divider.into(),
            },
            ..Default::default()
        }
    }));
    let send = widget::button::icon(icon::from_name("mail-send-symbolic"))
        .class(cosmic::theme::Button::Suggested)
        .on_press_maybe(ready.then_some(Message::QuickReplySend));
    widget::container(
        widget::row::with_capacity(2)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(field)
            .push(send),
    )
    .padding([spacing.space_s, spacing.space_l])
    .width(Length::Fill)
    .into()
}

/// What signing and encryption tell about a message: a line with an icon,
/// in a warning colour when something is wrong.
fn security_banner<'a>(secure: &'a crate::app::Secure, sender: &str) -> Element<'a, Message> {
    use crate::app::Secure;
    use mail_core::crypto::SigStatus;
    let spacing = cosmic::theme::spacing();
    let mut lines: Vec<(&'static str, String, bool)> = Vec::new();
    match secure {
        Secure::Opening => lines.push(("security-medium-symbolic", fl!("secure-opening"), false)),
        Secure::Failed(e) => lines.push((
            "dialog-warning-symbolic",
            fl!("secure-failed", error = e.clone()),
            true,
        )),
        Secure::Opened {
            encrypted,
            signature,
        } => {
            if *encrypted {
                lines.push(("security-high-symbolic", fl!("secure-encrypted"), false));
            }
            match signature {
                Some(SigStatus::Good { signer, trusted }) => {
                    // Signed by a key whose name does not match the sender.
                    let other = !signer.to_lowercase().contains(&sender.to_lowercase());
                    let text = match (other, trusted) {
                        (true, _) => fl!("secure-signed-other", signer = signer.clone()),
                        (false, true) => fl!("secure-signed-trusted", signer = signer.clone()),
                        (false, false) => fl!("secure-signed", signer = signer.clone()),
                    };
                    lines.push(("emblem-ok-symbolic", text, other));
                }
                Some(SigStatus::Bad { .. }) => {
                    lines.push(("dialog-error-symbolic", fl!("secure-bad"), true));
                }
                Some(SigStatus::Expired { signer }) => lines.push((
                    "dialog-warning-symbolic",
                    fl!("secure-expired", signer = signer.clone()),
                    true,
                )),
                Some(SigStatus::NoKey { key }) => lines.push((
                    "dialog-question-symbolic",
                    fl!("secure-no-key", key = key.clone()),
                    false,
                )),
                Some(SigStatus::Error(e)) => lines.push((
                    "dialog-warning-symbolic",
                    fl!("secure-check-failed", error = e.clone()),
                    true,
                )),
                None => {}
            }
        }
    }
    let warn = lines.iter().any(|l| l.2);
    let mut column = widget::column::with_capacity(lines.len()).spacing(spacing.space_xxxs);
    for (icon_name, text, _) in lines {
        column = column.push(
            widget::row::with_capacity(2)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .push(icon::from_name(icon_name).size(16))
                .push(widget::text::body(text)),
        );
    }
    let content: Element<'a, Message> = column.into();
    if warn {
        widget::container(content)
            .padding(spacing.space_xs)
            .width(Length::Fill)
            .class(cosmic::theme::Container::custom(|theme| {
                let warning = theme.cosmic().warning_color();
                cosmic::iced::widget::container::Style {
                    background: Some(cosmic::iced::Color::from(warning).scale_alpha(0.15).into()),
                    border: cosmic::iced::Border {
                        radius: 6.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            }))
            .into()
    } else {
        widget::container(content)
            .padding(spacing.space_xs)
            .width(Length::Fill)
            .class(cosmic::theme::Container::Secondary)
            .into()
    }
}

/// A meeting invitation above the message: what, when, where, who, and
/// buttons to answer it.
fn invite_card<'a>(id: MessageId, invite: &'a Invite, ctx: Html<'a>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let title = if invite.summary.trim().is_empty() {
        fl!("invite-untitled")
    } else {
        invite.summary.clone()
    };
    let mut details = widget::column::with_capacity(6)
        .spacing(spacing.space_xxxs)
        .push(
            widget::row::with_capacity(2)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .push(icon::from_name("x-office-calendar-symbolic").size(20))
                .push(widget::text::heading(title)),
        );
    if let Some(start) = invite.start {
        details = details.push(widget::text::body(when_text(start, invite.end)));
    }
    if let Some(place) = &invite.location {
        details = details.push(widget::text::body(fl!(
            "invite-where",
            place = place.clone()
        )));
    }
    if let Some(organizer) = &invite.organizer {
        details = details.push(widget::text::caption(fl!(
            "invite-organizer",
            name = organizer.display().into_owned()
        )));
    }
    match invite.method {
        Method::Request => {
            let answer = ctx.invite_answers.get(&id);
            let sending = matches!(answer, Some(None));
            // What the user said: here, or (sent earlier) in the invitation.
            let chosen = answer.copied().flatten().or_else(|| {
                invite
                    .attendee(ctx.me)
                    .map(|a| a.status)
                    .filter(|s| *s != PartStat::NeedsAction)
            });
            let button = |label: String, status: PartStat| -> Element<'a, Message> {
                let message = (!sending).then_some(Message::RespondInvite(id, status));
                if chosen == Some(status) {
                    widget::button::suggested(label)
                        .on_press_maybe(message)
                        .into()
                } else {
                    widget::button::standard(label)
                        .on_press_maybe(message)
                        .into()
                }
            };
            let status_text = match (sending, chosen) {
                (true, _) => Some(fl!("invite-sending")),
                (_, Some(PartStat::Accepted)) => Some(fl!("invite-you-accepted")),
                (_, Some(PartStat::Tentative)) => Some(fl!("invite-you-maybe")),
                (_, Some(PartStat::Declined)) => Some(fl!("invite-you-declined")),
                _ => None,
            };
            details = details.push(
                widget::flex_row(vec![
                    button(fl!("invite-accept"), PartStat::Accepted),
                    button(fl!("invite-maybe"), PartStat::Tentative),
                    button(fl!("invite-decline"), PartStat::Declined),
                ])
                .row_spacing(spacing.space_xxs)
                .column_spacing(spacing.space_xs),
            );
            if let Some(text) = status_text {
                details = details.push(widget::text::caption(text));
            }
        }
        Method::Cancel => {
            details = details.push(widget::text::body(fl!("invite-cancelled")));
            // `None` while removing, `Some` once done.
            match ctx.invite_answers.get(&id) {
                Some(Some(_)) => {}
                answer => {
                    details = details.push(
                        widget::button::standard(fl!("invite-remove"))
                            .leading_icon(icon::from_name("x-office-calendar-symbolic"))
                            .on_press_maybe(
                                answer.is_none().then_some(Message::RemoveCancelled(id)),
                            ),
                    );
                }
            }
        }
        Method::Reply => {
            if let Some(a) = invite.attendees.first() {
                let who = a.address.display().into_owned();
                details = details.push(widget::text::body(match a.status {
                    PartStat::Accepted => fl!("invite-they-accepted", name = who),
                    PartStat::Tentative => fl!("invite-they-maybe", name = who),
                    PartStat::Declined => fl!("invite-they-declined", name = who),
                    PartStat::NeedsAction => fl!("invite-they-replied", name = who),
                }));
            }
        }
        Method::Other => {}
    }
    widget::container(details)
        .padding(spacing.space_s)
        .width(Length::Fill)
        .class(cosmic::theme::Container::Secondary)
        .into()
}

/// "Wed Dec 2 2026, 10:00 – 11:00", in the computer's time zone when the
/// invitation says which zone it means.
fn when_text(start: When, end: Option<When>) -> String {
    const DAY: &str = "%a %b %-d %Y";
    match (start, end) {
        (When::Day(first), end) => {
            // An all-day event ends the day before its end date.
            let last = match end {
                Some(When::Day(e)) => e.pred_opt().unwrap_or(e),
                _ => first,
            };
            if last <= first {
                fl!("invite-all-day", day = first.format(DAY).to_string())
            } else {
                fl!(
                    "invite-days",
                    first = first.format(DAY).to_string(),
                    last = last.format(DAY).to_string()
                )
            }
        }
        (When::At(_), end) => {
            let s = start.local().expect("an exact moment");
            match end.and_then(|e| e.local()) {
                Some(e) if e.date_naive() == s.date_naive() => format!(
                    "{}, {} – {}",
                    s.format(DAY),
                    s.format("%H:%M"),
                    e.format("%H:%M")
                ),
                Some(e) => format!(
                    "{} – {}",
                    s.format("%a %b %-d %Y, %H:%M"),
                    e.format("%a %b %-d %Y, %H:%M")
                ),
                None => s.format("%a %b %-d %Y, %H:%M").to_string(),
            }
        }
        (When::Unzoned(t), _) => fl!(
            "invite-their-time",
            time = t.format("%a %b %-d %Y, %H:%M").to_string()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{CARD_NAME_CHARS, chat_text, file_kind, quote_start, short_name};

    #[test]
    fn the_quote_starts_after_the_reply() {
        let blocks = |text: &str| {
            let reply = mail_core::parse::strip_quoted(text);
            let parse = mail_core::document::from_plain;
            (parse(text), parse(&reply))
        };
        let (all, reply) = blocks("Yes.\n\nSee you.\n\nOn Mon, Ada <a@x.org> wrote:\n> When?");
        assert_eq!(quote_start(&all, &reply), reply.len());
        assert!(all.len() > reply.len());
        let (all, reply) = blocks("> When?\n\nAt noon.");
        assert_eq!(quote_start(&all, &reply), 0);
    }

    #[test]
    fn long_file_names_keep_their_start_and_extension() {
        let name = "spark_perf_bigquery_debian12-bigquery-perf-tpcds-1tb-ffd509.csv";
        let short = short_name(name, CARD_NAME_CHARS);
        assert_eq!(short.chars().count(), CARD_NAME_CHARS);
        assert!(short.starts_with("spark_perf_"));
        assert!(short.ends_with("-ffd509.csv"));
        assert_eq!(short_name("report.pdf", CARD_NAME_CHARS), "report.pdf");
    }

    #[test]
    fn a_file_kind_comes_from_its_extension() {
        assert_eq!(file_kind("application/octet-stream", "results.csv"), "CSV");
        assert_eq!(file_kind("application/pdf", "Claim form.PDF"), "PDF");
        assert_eq!(
            file_kind("application/octet-stream", "README"),
            "application/octet-stream"
        );
        assert_eq!(file_kind("text/plain", ".bashrc"), "text/plain");
    }

    #[test]
    fn chat_text_drops_link_annotations_and_gaps() {
        let raw = "Let us know!\n\n\n\n<https://www.example.com/?utm=1>\n\nHi Ada,\nSee <https://x.example/a> here.";
        assert_eq!(chat_text(raw), "Let us know!\n\nHi Ada,\nSee  here.");
    }
}

#[cfg(test)]
mod file_drag {
    use super::FileDrag;
    use cosmic::iced::clipboard::mime::AsMimeTypes;

    #[test]
    fn dragged_files_are_offered_as_uris() {
        let drag = FileDrag::new(std::path::Path::new(
            "/home/me/.cache/postnova/7/Q3 report#1.pdf",
        ));
        assert_eq!(drag.available().as_ref(), ["text/uri-list"]);
        let bytes = drag.as_bytes("text/uri-list").unwrap();
        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            "file:///home/me/.cache/postnova/7/Q3%20report%231.pdf\r\n"
        );
        assert!(drag.as_bytes("text/plain").is_none());
        // What a drop on the composer reads back.
        assert_eq!(
            crate::app::dropped_paths_for_tests(std::str::from_utf8(&bytes).unwrap()),
            [std::path::PathBuf::from(
                "/home/me/.cache/postnova/7/Q3 report#1.pdf"
            )]
        );
    }
}
