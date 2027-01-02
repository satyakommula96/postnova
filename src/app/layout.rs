// SPDX-License-Identifier: GPL-3.0-only

//! The main window's layout: floating panes, the dividers between them and their content.

use super::*;

/// A divider that can be dragged to resize the columns on either side.
/// Space around the floating panes (top: the header bar is above).
pub(super) const PANES_PADDING: [u16; 4] = [0, 8, 8, 8];
/// Width of the bar of spaces down the left, with names below its icons.
const RAIL: f32 = 52.0;
/// Its width without them. With the window's margin (7) and the panes'
/// padding (8) beside it, that is the header bar's height (47): the corner
/// is a square, and ☰, first in the header bar, is above the icons.
const RAIL_ICONS: f32 = 32.0;

/// Around a 20 px icon, to fill [`RAIL_ICONS`].
const ICON_PADDING: u16 = 6;

/// An icon shipped in the binary, drawn in the text colour: COSMIC's theme
/// has no clear icons for some actions (its mail-status icons are circles).
pub(super) fn bundled_icon(svg: &'static [u8]) -> widget::icon::Handle {
    let mut handle = widget::icon::from_svg_bytes(svg);
    handle.symbolic = true;
    handle
}

/// Shown until the first account is added: what Postnova is, what it does
/// well, and the one button that matters.
fn welcome_view<'a>() -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let logo = widget::icon(widget::icon::from_svg_bytes(include_bytes!(
        "../../resources/icons/hicolor/scalable/apps/io.github.satyakommula96.Postnova.svg"
    )))
    .size(128);
    // The logo over a soft glow and a faint orbit in the accent colour.
    let hero = cosmic::iced::widget::stack![
        widget::icon(widget::icon::from_svg_bytes(welcome_backdrop()))
            .width(Length::Fixed(BACKDROP_SIZE.0))
            .height(Length::Fixed(BACKDROP_SIZE.1)),
        widget::container(logo).center(Length::Fill),
    ]
    .width(Length::Fixed(BACKDROP_SIZE.0))
    .height(Length::Fixed(BACKDROP_SIZE.1));

    let feature = |icon: &'static str, title: String, body: String| {
        widget::row::with_capacity(2)
            .spacing(spacing.space_s)
            .align_y(Alignment::Center)
            .push(feature_icon(icon))
            .push(
                widget::column::with_capacity(2)
                    .spacing(2)
                    .width(Length::Fill)
                    .push(widget::text::heading(title))
                    .push(widget::text::caption(body)),
            )
    };
    let features = widget::container(
        widget::column::with_capacity(3)
            .spacing(spacing.space_m)
            .push(feature(
                "mail-send-receive-symbolic",
                fl!("welcome-push"),
                fl!("welcome-push-body"),
            ))
            .push(feature(
                "security-high-symbolic",
                fl!("welcome-private"),
                fl!("welcome-private-body"),
            ))
            .push(feature(
                "mail-folder-inbox-symbolic",
                fl!("welcome-together"),
                fl!("welcome-together-body"),
            )),
    )
    .padding(spacing.space_m)
    .width(Length::Fill)
    .class(cosmic::theme::Container::Card);

    // The big providers first; any other address below.
    let add = widget::column::with_capacity(3)
        .spacing(spacing.space_s)
        .width(Length::Fill)
        .push(add_account::choice_buttons(
            Message::OpenAddAccountWith,
            true,
        ))
        .push(add_account::divider_with(fl!("or")))
        .push(
            widget::button::suggested(fl!("other-email-account"))
                .leading_icon(widget::icon::from_name("list-add-symbolic"))
                .width(Length::Fill)
                .on_press(Message::OpenAddAccount),
        );

    let content = widget::column::with_capacity(8)
        .spacing(spacing.space_s)
        .align_x(Alignment::Center)
        .max_width(440.0)
        .push(hero)
        .push(widget::text::title1(fl!("welcome")))
        .push(
            widget::text::body(fl!("welcome-body"))
                .align_x(cosmic::iced::alignment::Horizontal::Center),
        )
        .push(widget::space::vertical().height(Length::Fixed(f32::from(spacing.space_s))))
        .push(features)
        .push(widget::space::vertical().height(Length::Fixed(f32::from(spacing.space_s))))
        .push(add)
        .push(
            widget::text::caption(fl!("welcome-providers"))
                .align_x(cosmic::iced::alignment::Horizontal::Center),
        );
    // Centred when it fits; scrolls in a short window instead of cutting
    // off the button.
    widget::container(
        widget::scrollable(
            widget::container(content)
                .center_x(Length::Fill)
                .padding(spacing.space_l),
        )
        .width(Length::Fill),
    )
    .center_y(Length::Fill)
    .into()
}

/// Width and height of the art behind the welcome screen's logo.
const BACKDROP_SIZE: (f32, f32) = (360.0, 176.0);

/// A glow, an orbit with a small planet and a few stars, in the theme's
/// accent colour, echoing the logo. Drawn behind the logo, so it follows the
/// accent colour and reads on light and dark themes.
fn welcome_backdrop() -> Vec<u8> {
    let accent = cosmic::theme::active().cosmic().accent_color();
    let [r, g, b] = [accent.red, accent.green, accent.blue].map(|c| (c * 255.0).round() as u8);
    let c = format!("#{r:02X}{g:02X}{b:02X}");
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="360" height="176" viewBox="0 12 360 176">
  <defs>
    <radialGradient id="glow" cx="180" cy="100" r="96" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="{c}" stop-opacity="0.6"/>
      <stop offset="0.6" stop-color="{c}" stop-opacity="0.2"/>
      <stop offset="1" stop-color="{c}" stop-opacity="0"/>
    </radialGradient>
  </defs>
  <circle cx="180" cy="100" r="96" fill="url(#glow)"/>
  <g transform="rotate(-14 180 100)" fill="none" stroke="{c}" stroke-linecap="round">
    <ellipse cx="180" cy="100" rx="160" ry="48" stroke-opacity="0.65" stroke-width="2.5"/>
    <ellipse cx="180" cy="100" rx="128" ry="36" stroke-opacity="0.35" stroke-width="1.5" stroke-dasharray="2 7"/>
  </g>
  <circle cx="318" cy="76" r="7" fill="{c}"/>
  <g fill="{c}">
    <circle cx="54" cy="44" r="2" opacity="0.5"/>
    <circle cx="300" cy="30" r="1.6" opacity="0.4"/>
    <circle cx="40" cy="150" r="1.4" opacity="0.35"/>
    <circle cx="276" cy="170" r="2" opacity="0.45"/>
    <path d="M86 22 l2 5 5 2 -5 2 -2 5 -2 -5 -5 -2 5 -2z" opacity="0.55"/>
    <path d="M330 142 l1.5 3.8 3.8 1.5 -3.8 1.5 -1.5 3.8 -1.5 -3.8 -3.8 -1.5 3.8 -1.5z" opacity="0.45"/>
  </g>
</svg>"##
    )
    .into_bytes()
}

/// A feature's icon in a circle tinted with the accent colour.
fn feature_icon<'a>(name: &'static str) -> Element<'a, Message> {
    let glyph = widget::icon::from_name(name)
        .size(18)
        .icon()
        .class(cosmic::theme::Svg::Custom(std::rc::Rc::new(
            |theme: &cosmic::Theme| cosmic::iced::widget::svg::Style {
                color: Some(theme.cosmic().accent_color().into()),
            },
        )));
    widget::container(glyph)
        .center(Length::Fixed(36.0))
        .class(cosmic::theme::Container::custom(|theme: &cosmic::Theme| {
            let mut tint: cosmic::iced::Color = theme.cosmic().accent_color().into();
            tint.a = 0.16;
            cosmic::iced::widget::container::Style {
                background: Some(tint.into()),
                border: cosmic::iced::Border {
                    radius: 18.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }))
        .into()
}

/// Behind a space's icon in the rail: a soft accent pill when it is the
/// space shown, as Gmail marks it; a hover tint otherwise.
fn space_pill(on: bool) -> cosmic::theme::Container<'static> {
    cosmic::theme::Container::custom(move |theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        let mut tint: cosmic::iced::Color = cosmic.accent.base.into();
        tint.a = 0.18;
        cosmic::iced::widget::container::Style {
            background: on.then(|| tint.into()),
            icon_color: on.then(|| cosmic.accent_text_color().into()),
            border: cosmic::iced::Border {
                radius: 16.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
}

/// A button in the rail: the theme's ordinary text colour (not the
/// accent), a soft tint on hover, and the same look when it has no press
/// of its own (the settings button, whose menu takes the press).
pub(super) fn rail_button() -> cosmic::theme::Button {
    let style = |hovered: bool, theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(theme.transparent).component;
        let mut s = cosmic::widget::button::Style::new();
        s.border_radius = cosmic.corner_radii.radius_m.into();
        s.text_color = Some(component.on.into());
        s.icon_color = Some(component.on.into());
        if hovered {
            s.background = Some(cosmic::iced::Color::from(component.hover).into());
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

/// A floating pane: a rounded card on the window background.
pub(super) fn pane<'a>(
    content: impl Into<Element<'a, Message>>,
) -> widget::Container<'a, Message, cosmic::Theme> {
    widget::container(content)
        .height(Length::Fill)
        .class(cosmic::theme::Container::custom(|theme: &cosmic::Theme| {
            let cosmic = theme.cosmic();
            let primary = cosmic.primary(theme.transparent);
            cosmic::iced::widget::container::Style {
                background: Some(cosmic::iced::Color::from(primary.base).into()),
                text_color: Some(primary.on.into()),
                border: cosmic::iced::Border {
                    radius: cosmic.corner_radii.radius_m.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }))
}

pub(super) fn splitter<'a>(which: Splitter, active: Option<Splitter>) -> Element<'a, Message> {
    let dragging = active == Some(which);
    let line = widget::container(
        widget::Space::new()
            .width(Length::Fixed(if dragging { 3.0 } else { 1.0 }))
            .height(Length::Fill),
    )
    .class(cosmic::theme::Container::custom(
        move |theme: &cosmic::Theme| {
            let cosmic = theme.cosmic();
            // The gap between the panes is the handle; the line shows
            // while dragging.
            let color: cosmic::iced::Color = if dragging {
                cosmic.accent.base.into()
            } else {
                cosmic::iced::Color::TRANSPARENT
            };
            cosmic::iced::widget::container::Style {
                background: Some(color.into()),
                ..Default::default()
            }
        },
    ));
    let handle = widget::container(line)
        .width(Length::Fixed(SPLITTER))
        .height(Length::Fill)
        .align_x(Alignment::Center);
    cosmic::iced::widget::mouse_area(handle)
        .interaction(cosmic::iced::mouse::Interaction::ResizingHorizontally)
        .on_press(Message::StartResize(which))
        .into()
}

/// The search field, so a shortcut can focus it.
pub(super) fn search_id() -> widget::Id {
    widget::Id::new("message-search")
}

impl App {
    /// The main window's content (see `view`, which times it).
    /// The window: the bar of spaces (mail, calendar, contacts) down the
    /// left, and the space on show.
    pub(super) fn main_view(&self) -> Element<'_, Message> {
        if !self.shows_rail() {
            return self.space_view();
        }
        widget::row::with_capacity(2)
            .push(self.rail())
            .push(self.space_view())
            .into()
    }

    /// Whether the bar of spaces is shown: not before the first account.
    pub(super) fn shows_rail(&self) -> bool {
        self.service.is_ok() && !self.accounts.is_empty()
    }

    /// Width of the bar of spaces.
    pub(super) fn rail_width(&self) -> f32 {
        if self.settings.rail_labels {
            RAIL
        } else {
            RAIL_ICONS
        }
    }

    /// The folders' ☰: Mail's own, so it can be pressed only there.
    pub(super) fn folders_button(&self) -> Element<'_, Message> {
        let mail = self.section == Section::Mail && self.drawer != Some(Drawer::Contacts);
        widget::button::icon(icon::from_name("open-menu-symbolic"))
            .icon_size(20)
            .padding(if self.settings.rail_labels {
                cosmic::theme::spacing().space_xs
            } else {
                ICON_PADDING
            })
            .tooltip(if self.show_sidebar {
                fl!("hide-sidebar")
            } else {
                fl!("show-sidebar")
            })
            .on_press_maybe(mail.then_some(Message::ToggleSidebar))
            .into()
    }

    /// The bar of spaces, as in Gmail: ☰ for the folders at the top, then
    /// Mail, Calendar and Contacts, each an icon with its name below, and
    /// the settings at the bottom. Without names (a setting), they are
    /// tooltips, and ☰ is in the header bar.
    fn rail(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        // Only where some account has them: not for a mail server found
        // to have no calendars or address books.
        let has = |service| {
            self.service
                .as_ref()
                .is_ok_and(|s| self.accounts.iter().any(|a| s.offers_dav(a, service)))
        };
        let contacts_open = self.drawer == Some(Drawer::Contacts);
        let labels = self.settings.rail_labels;
        let space = |icon_name: &'static str,
                     label: String,
                     on: bool,
                     message: Message|
         -> Element<'_, Message> {
            if !labels {
                let button = widget::button::custom(
                    widget::container(icon::from_name(icon_name).size(18))
                        .center(Length::Fixed(RAIL_ICONS))
                        .class(space_pill(on)),
                )
                .class(rail_button())
                .padding(0)
                .on_press(message);
                return widget::tooltip(
                    button,
                    widget::text::body(label),
                    widget::tooltip::Position::Right,
                )
                .into();
            }
            widget::button::custom(
                widget::column::with_capacity(2)
                    .spacing(2)
                    .width(Length::Fill)
                    .align_x(Alignment::Center)
                    .push(
                        widget::container(icon::from_name(icon_name).size(18))
                            .center_x(Length::Fixed(40.0))
                            .padding([4, 0])
                            .class(space_pill(on)),
                    )
                    .push(
                        widget::text(label)
                            .size(10)
                            .font(if on {
                                cosmic::font::semibold()
                            } else {
                                cosmic::font::default()
                            })
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    ),
            )
            .class(rail_button())
            .padding([spacing.space_xxs, 0])
            .width(Length::Fill)
            .on_press(message)
            .into()
        };
        let mail = self.section == Section::Mail && !contacts_open;
        let mut top = widget::column::with_capacity(4)
            .spacing(spacing.space_xs)
            .align_x(Alignment::Center)
            .push_maybe(labels.then(|| self.folders_button()))
            .push(space(
                "mail-folder-inbox-symbolic",
                fl!("section-mail"),
                mail,
                Message::ShowSection(Section::Mail),
            ));
        if has(mail_core::dav::Service::CalDav) {
            top = top.push(space(
                "x-office-calendar-symbolic",
                fl!("section-calendar"),
                self.section == Section::Calendar,
                Message::ShowSection(Section::Calendar),
            ));
        }
        if has(mail_core::dav::Service::CardDav) {
            top = top.push(space(
                "x-office-address-book-symbolic",
                fl!("contacts"),
                contacts_open,
                Message::OpenContacts,
            ));
        }
        // Settings, with Quit: a small menu (as the header's menu was).
        let gear = widget::button::icon(icon::from_name("preferences-system-symbolic"))
            .icon_size(20)
            .padding(if labels {
                spacing.space_xs
            } else {
                ICON_PADDING
            })
            .class(if self.settings_open {
                cosmic::theme::Button::Suggested
            } else {
                // The menu bar takes the press, so the button has none of
                // its own: without this it is drawn greyed out.
                rail_button()
            });
        let settings = {
            use cosmic::widget::menu;
            menu::bar(vec![menu::Tree::with_children(
                Element::from(gear),
                menu::items(
                    &HashMap::new(),
                    vec![
                        menu::Item::Button(fl!("settings"), None, MenuAction::Settings),
                        menu::Item::Divider,
                        menu::Item::Button(fl!("quit"), None, MenuAction::Quit),
                    ],
                ),
            )])
            .item_width(menu::ItemWidth::Uniform(200))
        };
        widget::column::with_capacity(3)
            .push(top)
            .push(widget::space::vertical())
            .push(settings)
            .padding([spacing.space_xs, 0, spacing.space_s, 0])
            .width(Length::Fixed(self.rail_width()))
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .into()
    }

    fn space_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        if let Err(e) = &self.service {
            return widget::container(widget::text::body(fl!("storage-error", error = e.as_str())))
                .center(Length::Fill)
                .into();
        }

        if self.accounts.is_empty() {
            return welcome_view();
        }
        if self.section == Section::Calendar {
            return self.calendar_page();
        }

        let show_account = !matches!(self.active, Mailbox::Folder(_)) && self.accounts.len() > 1;
        let toolbar = widget::row::with_capacity(3)
            .spacing(spacing.space_xxs)
            .align_y(Alignment::Center)
            .padding([
                spacing.space_s,
                spacing.space_s,
                spacing.space_xxs,
                spacing.space_s,
            ])
            .push(self.list_heading())
            .push(
                widget::button::icon(bundled_icon(include_bytes!(
                    "../../resources/icons/toolbar/filter-symbolic.svg"
                )))
                .tooltip(fl!("filter"))
                .selected(self.show_filters || self.list_filter != ListFilter::All)
                .on_press(Message::ToggleFilters),
            )
            .push(
                widget::button::icon(bundled_icon(include_bytes!(
                    "../../resources/icons/toolbar/select-messages-symbolic.svg"
                )))
                .tooltip(fl!("select-messages"))
                .selected(self.selecting)
                .on_press(Message::ToggleSelecting),
            )
            .push(
                widget::button::icon(bundled_icon(include_bytes!(
                    "../../resources/icons/toolbar/mark-all-read-symbolic.svg"
                )))
                .tooltip(fl!("mark-all-read"))
                .on_press_maybe(
                    self.messages
                        .iter()
                        .any(|m| m.unread)
                        .then_some(Message::MarkAllRead),
                ),
            )
            .push(
                widget::button::icon(icon::from_name("view-refresh-symbolic"))
                    .tooltip(if self.syncing.is_empty() {
                        fl!("refresh")
                    } else {
                        fl!("syncing")
                    })
                    .on_press_maybe(self.syncing.is_empty().then_some(Message::Refresh)),
            );
        let mut list = widget::column::with_capacity(5).push(toolbar);
        if let Some((folder, have, total)) = &self.backfill {
            list = list.push(
                widget::container(widget::text::caption(fl!(
                    "full-history-progress",
                    folder = folder.clone(),
                    have = have.to_string(),
                    total = total.to_string()
                )))
                .padding([
                    0,
                    spacing.space_s,
                    spacing.space_xxs,
                    spacing.space_s,
                ]),
            );
        }
        if self.show_filters || self.list_filter != ListFilter::All {
            let chip = |label: String, filter: ListFilter| {
                let button = if self.list_filter == filter {
                    widget::button::suggested(label)
                } else {
                    widget::button::standard(label)
                };
                button.on_press(Message::SetFilter(filter))
            };
            list = list.push(
                widget::row::with_capacity(3)
                    .spacing(spacing.space_xxs)
                    .padding([0, spacing.space_s, spacing.space_xxs, spacing.space_s])
                    .push(chip(fl!("filter-all"), ListFilter::All))
                    .push(chip(fl!("filter-unread"), ListFilter::Unread))
                    .push(chip(fl!("starred"), ListFilter::Starred)),
            );
        }
        if !self.offline.is_empty() {
            list = list.push(self.offline_bar());
        }
        if let Some(notice) = &self.notice {
            list = list.push(
                widget::container(
                    widget::warning(notice.as_str()).on_close(Message::DismissNotice),
                )
                .padding(spacing.space_xs),
            );
        }
        // The open folder's own Gmail label is not repeated on every card.
        let folder_label = match self.active {
            Mailbox::Folder(id) => self
                .folders
                .values()
                .flatten()
                .find(|f| f.id == id)
                .map(|f| f.path.as_str()),
            _ => None,
        };
        let list = list.push(message_list::view(
            &self.messages,
            self.selected,
            &self.picked,
            &self.accounts,
            show_account,
            !self.search.trim().is_empty(),
            message_list::ListStyle {
                compact: self.settings.compact_list,
                width: if self.settings.compact_list {
                    self.compact_list_width()
                } else {
                    self.settings.list_width
                },
                selecting: self.selecting,
                loading: self.list_loading,
                folder_label,
                pictures: self.pictures(),
                window: self.core.main_window_id(),
                menus: self.row_menus,
                snoozed_view: self.active == Mailbox::Snoozed,
                folders: &self.folders,
                threads: self.settings.conversation_tree.then_some(&self.threads),
            },
        ));
        // While searching: look on the server for mail not downloaded yet.
        let list = if self.search.trim().is_empty() {
            list
        } else {
            list.push(
                widget::container(
                    widget::button::standard(if self.server_searching {
                        fl!("searching-server")
                    } else {
                        fl!("search-server")
                    })
                    .leading_icon(icon::from_name("edit-find-symbolic"))
                    .on_press_maybe((!self.server_searching).then_some(Message::SearchServer)),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .padding(cosmic::theme::spacing().space_xs),
            )
        };

        // A message opened from a tab may no longer be in the list (another
        // folder or search shows, or a newer reply now heads its thread):
        // its conversation, loaded when it was opened, still has it.
        let selected = self.selected.and_then(|id| {
            self.messages
                .iter()
                .find(|m| m.id == id)
                .or_else(|| self.conversation.iter().find(|m| m.id == id))
                .or_else(|| self.conversation.last())
        });
        let role = selected.and_then(|m| self.roles.get(&m.folder_id).copied());
        // Built inside `responsive` so the pane's real width is known; it is
        // recorded for the next render and used to fit the email.
        let measured = self.reader_measured.clone();
        // The composer stays outside `responsive`, which rebuilds its content
        // on layout and would reset the text fields' focus and cursor.
        let reader: Element<'_, Message> = match &self.composer {
            Some(composer) if self.composer_window.is_none() => {
                composer.view().map(Message::Composer)
            }
            _ if !self.picked.is_empty() => self.bulk_view(),
            // Outside `responsive` too, to keep the selection's focus.
            _ if self.source.is_some() => self
                .source
                .as_ref()
                .map_or_else(|| widget::space::vertical().into(), Source::view),
            _ => cosmic::iced::widget::responsive(move |size| {
                measured.set(size.width);
                let content = reader::view(
                    selected,
                    role,
                    &self.conversation,
                    &self.bodies,
                    &self.expanded,
                    reader::Html {
                        pages: &self.pages,
                        remote_allowed: &self.remote_allowed,
                        offer_trust: self.settings.remote_images
                            != crate::settings::RemoteImages::Never,
                        simple: &self.simple_view,
                        recipients_open: &self.recipients_open,
                        me: &self.my_addresses,
                        sheet_width: self.sheet_width_for(size.width),
                        fit_width: &self.fit_width,
                        show_quoted: &self.show_quoted,
                        in_thread: self.conversation.len() > 1,
                        previews: self.settings.attachment_previews.then_some(&self.previews),
                        select_text: &self.select_text,
                        subject_select: self.subject_select.as_ref(),
                        move_targets: &self.move_targets,
                        pictures: self.pictures(),
                        move_menu: self.move_menu,
                        message_menu: self.message_menu,
                        show_all: self.show_all_messages,
                        invite_answers: &self.invite_answers,
                        dark_override: &self.dark_override,
                        quick_reply: &self.quick_reply,
                        dark_default: self.settings.email_theme.dark(cosmic::theme::is_dark()),
                        secure: &self.secure,
                        on_link: self.on_link,
                    },
                    if self.tree_focus.is_some() {
                        reader::Layout::Single
                    } else if self.settings.chat_view {
                        reader::Layout::Chat
                    } else {
                        reader::Layout::Stacked
                    },
                );
                widget::container(content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            })
            .into(),
        };

        let folders = || sidebar::SidebarData {
            accounts: &self.accounts,
            folders: &self.folders,
            favourites: self.favourites(),
            favourites_folded: self.settings.favourites_folded,
            dragged: self.dragged_favourite(),
            starred: self.starred,
            snoozed: self.snoozed,
            active: self.active,
            collapsed: if self.accounts.len() > 1 {
                self.accounts
                    .iter()
                    .map(|a| a.id)
                    .filter(|id| !self.settings.open_accounts.contains(id))
                    .collect()
            } else {
                self.collapsed.clone()
            },
            filter: &self.folder_filter,
            folder_menu: self.folder_menu,
            hovered: self.hovered_folder,
            drop_over: self.drop_over,
            queued: self.queued.len(),
            photos: &self.photos,
        };
        let sidebar = || sidebar::view(folders());
        // Collapsed (☰): the folders as a column of icons beside the list.

        if self.core.is_condensed() {
            let page = if self.show_sidebar {
                sidebar()
            } else if selected.is_some() || self.composer.is_some() {
                reader
            } else {
                list.into()
            };
            return widget::toaster::toaster(&self.toasts, page);
        }

        // Open message tabs above the reader.
        let tabs = if self.composer.is_none() && self.picked.is_empty() {
            self.tab_bar()
        } else {
            None
        };
        let reader: Element<'_, Message> = match tabs {
            Some(bar) => widget::column::with_capacity(2)
                .push(bar)
                .push(reader)
                .into(),
            None => reader,
        };
        let mut row = widget::row::with_capacity(5);
        if self.settings.compact_list {
            // Full width: the list, or the open message in its place.
            if self.show_sidebar {
                row = row
                    .push(pane(sidebar()).width(Length::Fixed(self.settings.sidebar_width)))
                    .push(splitter(Splitter::Sidebar, self.resizing));
            }
            let main: Element<'_, Message> = if selected.is_some() || self.composer.is_some() {
                reader
            } else {
                list.into()
            };
            let row = row
                .push(pane(main).width(Length::Fill))
                .padding(PANES_PADDING);
            return widget::toaster::toaster(&self.toasts, row);
        }
        if self.show_sidebar {
            row = row
                .push(pane(sidebar()).width(Length::Fixed(self.settings.sidebar_width)))
                .push(splitter(Splitter::Sidebar, self.resizing));
        }
        let row = row
            .push(pane(list).width(Length::Fixed(self.settings.list_width)))
            .push(splitter(Splitter::List, self.resizing))
            .push(pane(reader).width(Length::Fill))
            .padding(PANES_PADDING);
        widget::toaster::toaster(&self.toasts, row)
    }
}
