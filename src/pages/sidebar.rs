// SPDX-License-Identifier: GPL-3.0-only

//! The folder sidebar: a compose button, a folder filter, the favourite
//! folders, combined folders across all accounts, and each account's own
//! folders.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use cosmic::iced::{Alignment, Color, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::{Account, AccountId, Folder, FolderId, FolderRole};

use crate::app::{ComposeKind, FavouriteMsg, Message};
use crate::fl;

/// What the message list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mailbox {
    /// Folders with this role, across all accounts.
    Combined(FolderRole),
    /// Flagged messages across all accounts.
    Starred,
    /// Snoozed conversations, waiting to come back.
    Snoozed,
    Folder(FolderId),
}

/// Where in the sidebar a folder is: a favourite is there twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Favourites,
    Account,
}

pub struct SidebarData<'a> {
    pub accounts: &'a [Account],
    pub folders: &'a HashMap<AccountId, Vec<Folder>>,
    /// The favourites, of all accounts, in order.
    pub favourites: Vec<&'a Folder>,
    pub favourites_folded: bool,
    /// The favourite being dragged to another place.
    pub dragged: Option<FolderId>,
    pub starred: u32,
    pub snoozed: u32,
    pub active: Mailbox,
    /// Accounts whose folders are folded away.
    pub collapsed: HashSet<AccountId>,
    pub filter: &'a str,
    /// The folder whose menu (colours, Rename, Delete) is open.
    pub folder_menu: Option<(Section, FolderId)>,
    /// Messages waiting in the outbox.
    pub queued: usize,
    /// Address-book and directory photos, by address: an account whose
    /// own address has one shows it instead of its initials.
    pub photos: &'a super::message_list::Photos,
}

/// Between one row and the next.
const ROW_GAP: f32 = 2.0;

/// The combined folders, with several accounts: the everyday ones, in the
/// accounts' own order (Starred follows the inbox). Archive, Junk and
/// Trash are under each account, where they are cleaned up.
const COMBINED: [FolderRole; 3] = [FolderRole::Inbox, FolderRole::Drafts, FolderRole::Sent];

pub fn view<'a>(d: SidebarData<'a>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let filter = d.filter.trim().to_lowercase();
    let matches = |label: &str| filter.is_empty() || label.to_lowercase().contains(&filter);

    let compose = widget::button::custom(
        widget::row::with_capacity(2)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(icon::from_name("mail-message-new-symbolic").size(18))
            .push(widget::text::heading(fl!("new-message"))),
    )
    .class(cosmic::theme::Button::Suggested)
    .padding([spacing.space_xs, spacing.space_s])
    .width(Length::Fill)
    // Nothing to send from until an account is added.
    .on_press_maybe((!d.accounts.is_empty()).then_some(Message::Compose(ComposeKind::New)));
    let mut find = widget::text_input::search_input(fl!("find-folder"), d.filter)
        .on_input(Message::FolderFilter);
    if !d.filter.is_empty() {
        find = find.on_clear(Message::FolderFilter(String::new()));
    }

    let mut list = widget::column::with_capacity(32).spacing(ROW_GAP);

    // The favourites, once there are any.
    if !d.favourites.is_empty() {
        let folded = d.favourites_folded && filter.is_empty();
        list = list.push(favourites_title(folded));
        if !folded {
            for folder in &d.favourites {
                if matches(&folder_label(folder)) {
                    list = list.push(favourite_row(&d, folder, filter.is_empty()));
                    if d.folder_menu == Some((Section::Favourites, folder.id)) {
                        list = list.push(folder_menu(folder));
                    }
                }
            }
        }
    }

    // Combined folders, when there is more than one account to combine.
    if d.accounts.len() > 1 {
        list = list.push(section_title(fl!("all-accounts")));
        for role in COMBINED {
            let label = role_label(role);
            if !matches(&label) {
                continue;
            }
            let unread = if role == FolderRole::Inbox {
                d.folders
                    .values()
                    .flatten()
                    .filter(|f| f.role == Some(role))
                    .map(|f| f.unread)
                    .sum()
            } else {
                0
            };
            let row = folder_row(
                role_icon(Some(role)),
                role_color(Some(role)),
                label,
                unread,
                d.active == Mailbox::Combined(role),
                Mailbox::Combined(role),
                0,
            );
            list = list.push(row);
            if role == FolderRole::Inbox && matches(&fl!("starred")) {
                list = list.push(starred_row(&d, 0));
            }
        }
    }

    list = list.push(section_title(fl!("accounts")));
    for account in d.accounts {
        let collapsed = d.collapsed.contains(&account.id) && filter.is_empty();
        let photo = d.photos.get(&account.config.email.to_lowercase());
        list = list.push(account_row(account, photo, collapsed));
        if collapsed {
            continue;
        }
        let single = d.accounts.len() == 1;
        for folder in d.folders.get(&account.id).into_iter().flatten() {
            let label = folder_label(folder);
            if !matches(&label) {
                continue;
            }
            let row = own_folder_row(&d, folder, label, 1);
            list = list.push(with_menu(row.into(), Section::Account, folder.id));
            if d.folder_menu == Some((Section::Account, folder.id)) {
                list = list.push(folder_menu(folder));
            }
            // With one account there is no combined section; keep Starred handy.
            if single && folder.role == Some(FolderRole::Inbox) && matches(&fl!("starred")) {
                list = list.push(starred_row(&d, 1));
            }
        }
    }

    // Shown while messages wait to be sent.
    let outbox = (d.queued > 0).then(|| {
        widget::button::custom(
            widget::row::with_capacity(3)
                .spacing(spacing.space_s)
                .align_y(Alignment::Center)
                .push(icon::from_name("mail-folder-outbox-symbolic").size(16))
                .push(widget::text::body(fl!("outbox")))
                .push(widget::space::horizontal())
                .push(widget::text::caption(d.queued.to_string())),
        )
        .class(row_class(false))
        .padding([spacing.space_xxs, spacing.space_s])
        .width(Length::Fill)
        .on_press(Message::OpenOutbox)
    });
    widget::column::with_capacity(8)
        .spacing(spacing.space_s)
        .padding([spacing.space_s, spacing.space_s])
        .push(compose)
        .push(find)
        .push(widget::scrollable(list.padding([0, spacing.space_s, 0, 0])).height(Length::Fill))
        // Settings and Quit are in the header menu.
        .push_maybe(outbox)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The row of an account's own folder, here and among the favourites.
fn own_folder_row<'a>(
    d: &SidebarData<'a>,
    folder: &Folder,
    label: String,
    indent: u16,
) -> widget::Button<'a, Message> {
    folder_button(
        role_icon(folder.role),
        folder
            .color
            .map(|[r, g, b]| Color::from_rgb8(r, g, b))
            .or_else(|| role_color(folder.role)),
        label,
        folder.unread,
        d.active == Mailbox::Folder(folder.id),
        Mailbox::Folder(folder.id),
        indent,
    )
}

/// A favourite: opened with a click, and dragged to another place among
/// them when `movable`.
fn favourite_row<'a>(
    d: &SidebarData<'a>,
    folder: &'a Folder,
    movable: bool,
) -> Element<'a, Message> {
    let id = folder.id;
    let mut label = folder_label(folder);
    // Two accounts' inboxes, say, are told apart.
    let shared = d
        .favourites
        .iter()
        .any(|f| f.account_id != folder.account_id && folder_label(f) == label);
    if shared && let Some(account) = d.accounts.iter().find(|a| a.id == folder.account_id) {
        label = fl!(
            "notify-folder-in-account",
            folder = label,
            account = account.title()
        );
    }
    let mut row = own_folder_row(d, folder, label, 0);
    if d.dragged == Some(id) {
        row = row.class(lifted_class(d.active == Mailbox::Folder(id)));
    }
    if movable {
        row = row.on_press_down_with_rectangle(move |_, bounds| {
            Message::Favourite(FavouriteMsg::Press(id, bounds.height + ROW_GAP))
        });
    }
    with_menu(row.into(), Section::Favourites, id)
}

/// A folder's row, its menu opened with a right click.
fn with_menu<'a>(
    row: Element<'a, Message>,
    section: Section,
    id: FolderId,
) -> Element<'a, Message> {
    cosmic::iced::widget::mouse_area(row)
        .on_right_press(Message::ToggleFolderMenu(section, id))
        .into()
}

/// The menu under a folder: in or out of the favourites, and how much of
/// it is kept offline; your own folders and labels also a colour, Rename
/// and Delete.
fn folder_menu<'a>(folder: &Folder) -> Element<'a, Message> {
    let own = folder.role.is_none();
    let favourite = folder.favourite.is_some();
    widget::column::with_capacity(5)
        .spacing(ROW_GAP)
        .push(menu_row(
            "emblem-favorite-symbolic",
            if favourite {
                fl!("remove-favourite")
            } else {
                fl!("add-favourite")
            },
            Message::Favourite(FavouriteMsg::Set(folder.id, !favourite)),
        ))
        .push_maybe(own.then(|| color_picker(folder)))
        .push(offline_picker(folder))
        .push_maybe(own.then(|| {
            menu_row(
                "edit-symbolic",
                fl!("rename-folder"),
                Message::AskRenameFolder(folder.id),
            )
        }))
        .push_maybe(own.then(|| {
            menu_row(
                "user-trash-symbolic",
                fl!("delete-folder"),
                Message::AskDeleteFolder(folder.id),
            )
        }))
        .into()
}

fn starred_row<'a>(d: &SidebarData<'a>, indent: u16) -> Element<'a, Message> {
    let starred = folder_row(
        "starred-symbolic",
        Some(Color::from_rgb8(0xe5, 0xa5, 0x0a)),
        fl!("starred"),
        d.starred,
        d.active == Mailbox::Starred,
        Mailbox::Starred,
        indent,
    );
    // Snoozed shows while anything is snoozed (or it is open).
    if d.snoozed == 0 && d.active != Mailbox::Snoozed {
        return starred;
    }
    widget::column::with_capacity(2)
        .push(starred)
        .push(folder_row(
            "alarm-symbolic",
            None,
            fl!("snoozed"),
            d.snoozed,
            d.active == Mailbox::Snoozed,
            Mailbox::Snoozed,
            indent,
        ))
        .into()
}

fn section_title<'a>(title: String) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    widget::row::with_capacity(1)
        .align_y(Alignment::Center)
        .padding([
            spacing.space_xs,
            spacing.space_xs,
            spacing.space_xxs,
            spacing.space_xs,
        ])
        .push(widget::text::caption_heading(title.to_uppercase()).width(Length::Fill))
        .into()
}

/// The favourites' title, which folds them away.
fn favourites_title<'a>(folded: bool) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    widget::button::custom(
        widget::row::with_capacity(2)
            .align_y(Alignment::Center)
            .push(
                widget::text::caption_heading(fl!("favourites").to_uppercase())
                    // As bright as the titles that are not buttons.
                    .class(cosmic::theme::Text::Custom(|theme| {
                        cosmic::iced::widget::text::Style {
                            color: Some(theme.cosmic().on_bg_color().into()),
                            ..Default::default()
                        }
                    }))
                    .width(Length::Fill),
            )
            .push(chevron(folded)),
    )
    .class(row_class(false))
    .padding([spacing.space_xxs, spacing.space_xs])
    .width(Length::Fill)
    .on_press(Message::Favourite(FavouriteMsg::Fold))
    .into()
}

/// Whether what is under a title is folded away.
fn chevron(folded: bool) -> icon::Named {
    icon::from_name(if folded {
        "pan-end-symbolic"
    } else {
        "pan-down-symbolic"
    })
    .size(16)
}

fn account_row<'a>(
    account: &'a Account,
    photo: Option<&widget::image::Handle>,
    collapsed: bool,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let [r, g, b] = account.color;
    let initials: String = account
        .title()
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let initials = widget::container(
        widget::text::caption_heading(if initials.is_empty() {
            "?".into()
        } else {
            initials
        })
        .class(cosmic::theme::Text::Color(Color::WHITE)),
    )
    .center(Length::Fixed(30.0))
    .class(cosmic::theme::Container::custom(move |_| {
        cosmic::iced::widget::container::Style {
            background: Some(Color::from_rgb8(r, g, b).into()),
            border: cosmic::iced::Border {
                radius: 15.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }));
    let avatar: Element<'a, Message> = match photo {
        Some(photo) => widget::image(photo.clone())
            .width(Length::Fixed(30.0))
            .height(Length::Fixed(30.0))
            .border_radius(15.0)
            .into(),
        None => initials.into(),
    };
    let names = widget::column::with_capacity(2)
        .push(
            // One line each, ending in "…" where they do not fit.
            widget::text::heading(account.title())
                .wrapping(cosmic::iced::widget::text::Wrapping::None)
                .ellipsize(ONE_LINE)
                .width(Length::Fill),
        )
        .push(
            widget::text::caption(&account.config.email)
                .wrapping(cosmic::iced::widget::text::Wrapping::None)
                .ellipsize(ONE_LINE)
                .width(Length::Fill),
        )
        .width(Length::Fill);

    let content = widget::row::with_capacity(3)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(chevron(collapsed))
        .push(avatar)
        .push(names);
    widget::button::custom(content)
        .class(row_class(false))
        .padding([spacing.space_xxs, spacing.space_xxs])
        .width(Length::Fill)
        .on_press(Message::ToggleAccount(account.id))
        .into()
}

fn folder_row<'a>(
    icon_name: &'static str,
    color: Option<Color>,
    label: String,
    count: u32,
    selected: bool,
    target: Mailbox,
    indent: u16,
) -> Element<'a, Message> {
    folder_button(icon_name, color, label, count, selected, target, indent).into()
}

fn folder_button<'a>(
    icon_name: &'static str,
    color: Option<Color>,
    label: String,
    count: u32,
    selected: bool,
    target: Mailbox,
    indent: u16,
) -> widget::Button<'a, Message> {
    let spacing = cosmic::theme::spacing();
    // Folders and labels without a colour of their own are drawn in a
    // muted text colour, lighter than the names beside them.
    let glyph = icon::from_name(icon_name)
        .size(18)
        .icon()
        .class(cosmic::theme::Svg::Custom(Rc::new(
            move |theme: &cosmic::Theme| {
                let muted = || {
                    let on: Color = theme
                        .cosmic()
                        .background(theme.transparent)
                        .component
                        .on
                        .into();
                    Color { a: 0.6, ..on }
                };
                cosmic::iced::widget::svg::Style {
                    color: Some(color.unwrap_or_else(muted)),
                }
            },
        )));
    let mut row = widget::row::with_capacity(3)
        .spacing(spacing.space_s)
        .align_y(Alignment::Center)
        .push(glyph)
        .push(
            // One line, ending in "…" before the unread count.
            if selected {
                widget::text::heading(label)
            } else {
                widget::text::body(label)
            }
            .wrapping(cosmic::iced::widget::text::Wrapping::None)
            .ellipsize(ONE_LINE)
            .width(Length::Fill),
        );
    if count > 0 {
        row = row.push(pill(count, selected));
    }
    widget::button::custom(row)
        .class(row_class(selected))
        .padding([
            spacing.space_xxs,
            spacing.space_s,
            spacing.space_xxs,
            spacing.space_s + indent * 16,
        ])
        .width(Length::Fill)
        .on_press(Message::SelectMailbox(target))
}

/// A rounded unread-count badge.
fn pill<'a>(count: u32, selected: bool) -> Element<'a, Message> {
    widget::container(widget::text::caption_heading(count.to_string()))
        .padding([0, 8])
        .class(cosmic::theme::Container::custom(
            move |theme: &cosmic::Theme| {
                let cosmic = theme.cosmic();
                let (bg, fg): (Color, Color) = if selected {
                    (cosmic.accent.base.into(), cosmic.accent.on.into())
                } else {
                    let on: Color = cosmic.background(theme.transparent).component.on.into();
                    (Color { a: 0.10, ..on }, on)
                };
                cosmic::iced::widget::container::Style {
                    background: Some(bg.into()),
                    text_color: Some(fg),
                    border: cosmic::iced::Border {
                        radius: 10.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            },
        ))
        .into()
}

fn row_style(selected: bool, hovered: bool, theme: &cosmic::Theme) -> widget::button::Style {
    let cosmic = theme.cosmic();
    let component = &cosmic.background(theme.transparent).component;
    let mut s = widget::button::Style::new();
    s.border_radius = cosmic.corner_radii.radius_s.into();
    s.text_color = Some(component.on.into());
    s.icon_color = Some(component.on.into());
    if selected {
        let mut tint: Color = cosmic.accent.base.into();
        tint.a = 0.16;
        s.background = Some(tint.into());
        s.text_color = Some(cosmic.accent_text_color().into());
    } else if hovered {
        s.background = Some(Color::from(component.hover).into());
    }
    s
}

/// Sidebar row: transparent, soft accent when selected.
fn row_class(selected: bool) -> cosmic::theme::Button {
    cosmic::theme::Button::Custom {
        active: Box::new(move |_, t| row_style(selected, false, t)),
        disabled: Box::new(move |t| row_style(selected, false, t)),
        hovered: Box::new(move |_, t| row_style(selected, true, t)),
        pressed: Box::new(move |_, t| row_style(selected, true, t)),
    }
}

/// The row being dragged, wherever the pointer is: outlined.
fn lifted_class(selected: bool) -> cosmic::theme::Button {
    let style = move |t: &cosmic::Theme| {
        let mut s = row_style(selected, true, t);
        s.border_width = 1.0;
        s.border_color = t.cosmic().accent.base.into();
        s
    };
    cosmic::theme::Button::Custom {
        active: Box::new(move |_, t| style(t)),
        disabled: Box::new(style),
        hovered: Box::new(move |_, t| style(t)),
        pressed: Box::new(move |_, t| style(t)),
    }
}

pub fn role_label(role: FolderRole) -> String {
    match role {
        FolderRole::Inbox => fl!("folder-inbox"),
        FolderRole::Drafts => fl!("folder-drafts"),
        FolderRole::Sent => fl!("folder-sent"),
        FolderRole::Archive => fl!("folder-archive"),
        FolderRole::Junk => fl!("folder-junk"),
        FolderRole::Trash => fl!("folder-trash"),
    }
}

pub fn folder_label(folder: &Folder) -> String {
    folder
        .role
        .map(role_label)
        .unwrap_or_else(|| folder.name.clone())
}

fn role_icon(role: Option<FolderRole>) -> &'static str {
    match role {
        Some(FolderRole::Inbox) => "mail-folder-inbox-symbolic",
        Some(FolderRole::Drafts) => "pencil-symbolic",
        Some(FolderRole::Sent) => "mail-send-symbolic",
        Some(FolderRole::Archive) => "mail-archive-symbolic",
        Some(FolderRole::Junk) => "mail-mark-junk-symbolic",
        Some(FolderRole::Trash) => "user-trash-symbolic",
        None => "folder-symbolic",
    }
}

fn role_color(role: Option<FolderRole>) -> Option<Color> {
    let rgb = |r, g, b| Some(Color::from_rgb8(r, g, b));
    match role {
        Some(FolderRole::Inbox) => rgb(0x35, 0x84, 0xe4),
        Some(FolderRole::Drafts) => rgb(0xc0, 0x61, 0xcb),
        Some(FolderRole::Sent) => rgb(0x1c, 0x9b, 0xd8),
        Some(FolderRole::Archive) => rgb(0x91, 0x41, 0xac),
        Some(FolderRole::Junk) => rgb(0xe5, 0x8e, 0x0a),
        Some(FolderRole::Trash) => rgb(0xe0, 0x1b, 0x24),
        None => None,
    }
}

/// Colours offered for folders and labels.
pub const FOLDER_COLORS: [[u8; 3]; 8] = [
    [0xe0, 0x1b, 0x24],
    [0xe6, 0x61, 0x00],
    [0xd4, 0xa0, 0x0b],
    [0x2e, 0xa0, 0x4c],
    [0x00, 0x8f, 0x9b],
    [0x35, 0x84, 0xe4],
    [0x91, 0x41, 0xac],
    [0xc0, 0x46, 0x8c],
];

/// A row of colour dots under a folder, and one to go back to no colour.
fn color_picker<'a>(folder: &Folder) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let id = folder.id;
    let current = folder.color;
    let dot = |color: Option<[u8; 3]>| -> Element<'a, Message> {
        let selected = current == color;
        let inner = widget::container(widget::space::horizontal())
            .width(Length::Fixed(16.0))
            .height(Length::Fixed(16.0))
            .class(cosmic::theme::Container::custom(move |theme| {
                let cosmic = theme.cosmic();
                let on: Color = cosmic.on_bg_color().into();
                cosmic::iced::widget::container::Style {
                    background: color.map(|[r, g, b]| Color::from_rgb8(r, g, b).into()),
                    border: cosmic::iced::Border {
                        radius: 8.0.into(),
                        // "No colour" is an empty ring.
                        width: if selected {
                            2.5
                        } else if color.is_none() {
                            1.0
                        } else {
                            0.0
                        },
                        color: if color.is_none() && !selected {
                            Color { a: 0.5, ..on }
                        } else {
                            on
                        },
                    },
                    ..Default::default()
                }
            }));
        let button = widget::button::custom(inner)
            .padding(2)
            .class(cosmic::theme::Button::Text)
            .on_press(Message::SetFolderColor(id, color));
        if color.is_none() {
            widget::tooltip(
                button,
                widget::text::caption(fl!("no-color")),
                widget::tooltip::Position::Bottom,
            )
            .into()
        } else {
            button.into()
        }
    };
    let mut row = widget::row::with_capacity(FOLDER_COLORS.len() + 1)
        .spacing(2)
        .align_y(Alignment::Center)
        .push(dot(None));
    for color in FOLDER_COLORS {
        row = row.push(dot(Some(color)));
    }
    widget::container(row)
        .padding([
            spacing.space_xxxs,
            spacing.space_xs,
            spacing.space_xxxs,
            spacing.space_l,
        ])
        .into()
}

/// How much of a folder is kept on this computer: newest messages, a
/// time span or everything, and whether bodies are downloaded too.
fn offline_picker<'a>(folder: &Folder) -> Element<'a, Message> {
    use mail_core::models::{Keep, Offline};
    let spacing = cosmic::theme::spacing();
    let id = folder.id;
    let current = folder.offline;
    let choice = |keep: Keep, label: String| -> Element<'a, Message> {
        let chosen = current.keep == keep;
        widget::button::custom(
            widget::row::with_capacity(2)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .push(
                    widget::container(
                        chosen.then(|| icon::from_name("object-select-symbolic").size(14)),
                    )
                    .width(Length::Fixed(14.0)),
                )
                .push(widget::text::body(label)),
        )
        .class(row_class(false))
        .padding([spacing.space_xxxs, spacing.space_s, spacing.space_xxxs, 44])
        .width(Length::Fill)
        .on_press(Message::SetFolderOffline(id, Offline { keep, ..current }))
        .into()
    };
    let bodies = widget::container(
        widget::checkbox(current.bodies)
            .label(fl!("keep-offline-bodies"))
            .on_toggle(move |bodies| Message::SetFolderOffline(id, Offline { bodies, ..current })),
    )
    .padding([spacing.space_xxs, spacing.space_s, spacing.space_xxs, 44]);
    widget::column::with_capacity(6)
        .push(
            widget::container(widget::text::caption_heading(fl!("keep-offline"))).padding([
                spacing.space_xxs,
                spacing.space_s,
                0,
                44,
            ]),
        )
        .push(choice(Keep::Newest, fl!("keep-newest")))
        .push(choice(Keep::Days(30), fl!("keep-days", days = 30)))
        .push(choice(Keep::Days(365), fl!("keep-days", days = 365)))
        .push(choice(Keep::All, fl!("keep-all")))
        .push(bodies)
        .into()
}

/// A compact menu entry under an account.
fn menu_row<'a>(icon_name: &'static str, label: String, msg: Message) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    widget::button::custom(
        widget::row::with_capacity(2)
            .spacing(spacing.space_s)
            .align_y(Alignment::Center)
            .push(icon::from_name(icon_name).size(16))
            .push(widget::text::body(label)),
    )
    .class(row_class(false))
    .padding([spacing.space_xxs, spacing.space_s, spacing.space_xxs, 44])
    .width(Length::Fill)
    .on_press(msg)
    .into()
}

/// Shortens text to `max` characters with an ellipsis.
/// Text kept to one line, ending in "…" where it does not fit.
pub const ONE_LINE: cosmic::iced::core::text::Ellipsize = cosmic::iced::core::text::Ellipsize::End(
    cosmic::iced::core::text::EllipsizeHeightLimit::Lines(1),
);

pub fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}
