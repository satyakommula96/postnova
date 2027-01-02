// SPDX-License-Identifier: GPL-3.0-only

//! The settings drawer, in tabs: General, Notifications, Mail & privacy and
//! Accounts, so each fits without a long scroll.

use super::*;

/// The settings drawer's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Notifications,
    Privacy,
    Accounts,
    Rules,
    Shortcuts,
    About,
}

impl SettingsTab {
    const ALL: [Self; 7] = [
        Self::General,
        Self::Notifications,
        Self::Privacy,
        Self::Accounts,
        Self::Rules,
        Self::Shortcuts,
        Self::About,
    ];

    fn label(self) -> String {
        match self {
            Self::General => fl!("settings-general"),
            Self::Notifications => fl!("notifications"),
            Self::Privacy => fl!("settings-privacy"),
            Self::Accounts => fl!("accounts"),
            Self::Rules => fl!("rules"),
            Self::Shortcuts => fl!("keyboard-shortcuts"),
            Self::About => fl!("about"),
        }
    }
}

impl App {
    pub(super) fn settings_view(&self) -> Element<'_, Message> {
        let tab = self.settings_tab;
        let page: Element<'_, Message> = match tab {
            SettingsTab::General => self.general_settings(),
            SettingsTab::Notifications => self.notification_settings(),
            SettingsTab::Privacy => self.privacy_settings(),
            SettingsTab::Accounts => self.account_settings(),
            SettingsTab::Rules => self.rule_settings(),
            SettingsTab::Shortcuts => shortcuts_list(),
            SettingsTab::About => {
                widget::about(&self.about, |url| Message::OpenLink(url.to_owned()))
            }
        };
        widget::column::with_capacity(2)
            .spacing(cosmic::theme::spacing().space_m)
            .push(
                // Buttons sized to their labels (a segmented control squeezes
                // them to equal widths and cuts long names), wrapping when
                // space is short. They stay put; the page below scrolls.
                widget::flex_row(
                    SettingsTab::ALL
                        .into_iter()
                        .map(|t| {
                            let button = if t == tab {
                                widget::button::suggested(t.label())
                            } else {
                                widget::button::text(t.label())
                            };
                            button.on_press(Message::SettingsTab(t)).into()
                        })
                        .collect(),
                )
                .row_spacing(cosmic::theme::spacing().space_xxs)
                .column_spacing(cosmic::theme::spacing().space_xxs),
            )
            .push(
                // The space on the right keeps the scrollbar off the page.
                widget::scrollable(widget::container(page).padding([
                    0,
                    cosmic::theme::spacing().space_s,
                    0,
                    0,
                ]))
                .height(Length::Fixed(460.0)),
            )
            .into()
    }

    fn general_settings(&self) -> Element<'_, Message> {
        widget::settings::section()
            .title(fl!("appearance"))
            .add(widget::settings::item(
                fl!("rail-labels"),
                widget::toggler(self.settings.rail_labels).on_toggle(Message::SetRailLabels),
            ))
            .add(widget::settings::item(
                fl!("compact-list"),
                widget::toggler(self.settings.compact_list).on_toggle(Message::SetCompactList),
            ))
            .add(widget::settings::item(
                fl!("chat-view"),
                widget::toggler(self.settings.chat_view).on_toggle(Message::SetChatView),
            ))
            .add(widget::settings::item(
                fl!("conversation-tree"),
                widget::toggler(self.settings.conversation_tree)
                    .on_toggle(Message::SetConversationTree),
            ))
            .add(widget::settings::item(
                fl!("composer-window"),
                widget::toggler(self.settings.composer_window)
                    .on_toggle(Message::SetComposerWindow),
            ))
            .add(widget::settings::item(
                fl!("spelling"),
                widget::dropdown(
                    &self.spelling.labels,
                    self.spelling.position(&self.settings.spelling),
                    Message::SetSpelling,
                ),
            ))
            .add(widget::settings::item(
                fl!("email-theme"),
                widget::dropdown(
                    &self.email_theme_labels,
                    crate::settings::EmailTheme::ALL
                        .iter()
                        .position(|t| *t == self.settings.email_theme),
                    Message::SetEmailTheme,
                ),
            ))
            .add(widget::settings::item(
                fl!("week-starts-sunday"),
                widget::toggler(self.settings.week_starts_sunday)
                    .on_toggle(Message::SetWeekStartsSunday),
            ))
            .into()
    }

    fn notification_settings(&self) -> Element<'_, Message> {
        let mut section = widget::settings::section()
            .add(widget::settings::item(
                fl!("show-notifications"),
                widget::toggler(self.settings.notifications).on_toggle(Message::SetNotifications),
            ))
            .add(widget::settings::item(
                fl!("notification-sound"),
                widget::toggler(self.settings.notification_sound)
                    .on_toggle(Message::SetNotificationSound),
            ));
        if self.settings.notification_sound {
            section = section.add(widget::settings::item(
                fl!("mail-sound"),
                widget::dropdown(
                    &self.mail_sound_labels,
                    mail_sound_choices()
                        .iter()
                        .position(|(id, _)| *id == self.settings.mail_sound),
                    Message::SetMailSound,
                ),
            ));
        }
        section = section.add(widget::settings::item(
            fl!("meeting-reminders"),
            widget::toggler(self.settings.meeting_reminders)
                .on_toggle(Message::SetMeetingReminders),
        ));
        if self.settings.meeting_reminders {
            section = section.add(widget::settings::item(
                fl!("reminder-sound"),
                widget::dropdown(
                    &self.reminder_sound_labels,
                    reminder_sound_choices()
                        .iter()
                        .position(|(id, _)| *id == self.settings.reminder_sound),
                    Message::SetReminderSound,
                ),
            ));
        }
        // The user's own folders (Gmail labels), folded into one row; the
        // inboxes always notify.
        let several = self.accounts.len() > 1;
        let folders: Vec<(&Account, &Folder)> = self
            .accounts
            .iter()
            .flat_map(|a| {
                self.folders
                    .get(&a.id)
                    .into_iter()
                    .flatten()
                    .filter(|f| f.role.is_none())
                    .map(move |f| (a, f))
            })
            .collect();
        if !folders.is_empty() {
            let on = folders
                .iter()
                .filter(|(_, f)| self.settings.notify_folders.contains(&f.id))
                .count();
            section = section.add(
                widget::settings::item::builder(fl!("notify-folders"))
                    .description(fl!("notify-folders-count", on = on, all = folders.len()))
                    .control(
                        widget::button::icon(icon::from_name(if self.notify_folders_open {
                            "go-up-symbolic"
                        } else {
                            "go-down-symbolic"
                        }))
                        .on_press(Message::ToggleNotifyFolders),
                    ),
            );
            if self.notify_folders_open {
                for (account, folder) in folders {
                    let label = sidebar::folder_label(folder);
                    let label = if several {
                        fl!(
                            "notify-folder-in-account",
                            folder = label,
                            account = account.config.email.clone()
                        )
                    } else {
                        label
                    };
                    let id = folder.id;
                    section = section.add(widget::settings::item(
                        label,
                        widget::toggler(self.settings.notify_folders.contains(&id))
                            .on_toggle_maybe(
                                self.settings
                                    .notifications
                                    .then_some(move |on| Message::SetNotifyFolder(id, on)),
                            ),
                    ));
                }
            }
        }
        section.into()
    }

    fn privacy_settings(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let trusted =
            self.settings.trusted_image_senders.len() + self.settings.trusted_image_domains.len();
        // Blocked senders, each with Unblock.
        let mut blocked = widget::settings::section().title(fl!("blocked-senders"));
        if self.blocked.is_empty() {
            blocked = blocked.add(widget::settings::item_row(vec![
                widget::text::caption(fl!("blocked-senders-none")).into(),
            ]));
        }
        for pattern in &self.blocked {
            blocked = blocked.add(widget::settings::item(
                pattern.as_str(),
                widget::button::standard(fl!("unblock"))
                    .on_press(Message::UnblockSender(pattern.clone())),
            ));
        }
        widget::column::with_capacity(3)
            .spacing(spacing.space_m)
            .push(
                widget::settings::section()
                    .title(fl!("background"))
                    .add(widget::settings::item(
                        fl!("run-in-background"),
                        widget::toggler(self.settings.run_in_background)
                            .on_toggle(Message::SetRunInBackground),
                    ))
                    .add(widget::settings::item(
                        fl!("start-at-login"),
                        // Starting hidden only makes sense when the app runs on.
                        widget::toggler(crate::background::starts_at_login()).on_toggle_maybe(
                            self.settings
                                .run_in_background
                                .then_some(Message::SetStartAtLogin),
                        ),
                    )),
            )
            .push(
                widget::settings::section()
                    .title(fl!("privacy"))
                    .add(
                        widget::settings::item::builder(fl!("sender-logos"))
                            .description(fl!("sender-logos-hint"))
                            .toggler(self.settings.sender_logos, Message::SetSenderLogos),
                    )
                    .add(
                        widget::settings::item::builder(fl!("attachment-previews"))
                            .description(fl!("attachment-previews-hint"))
                            .toggler(
                                self.settings.attachment_previews,
                                Message::SetAttachmentPreviews,
                            ),
                    )
                    .add(
                        widget::settings::item::builder(fl!("remote-images"))
                            .description(fl!("remote-images-hint"))
                            .control(widget::dropdown(
                                &self.remote_images_labels,
                                crate::settings::RemoteImages::ALL
                                    .iter()
                                    .position(|r| *r == self.settings.remote_images),
                                Message::SetRemoteImages,
                            )),
                    )
                    .add(widget::settings::flex_item(
                        fl!("trusted-senders", count = trusted),
                        widget::button::standard(fl!("forget-all"))
                            .on_press_maybe((trusted > 0).then_some(Message::ForgetTrustedImages)),
                    )),
            )
            .push(blocked)
            .push(
                widget::settings::section()
                    .title(fl!("encryption-keys"))
                    .add(
                        widget::settings::item::builder(fl!("import-key-title"))
                            .description(fl!("encryption-keys-hint"))
                            .control(
                                widget::button::standard(fl!("import-key"))
                                    .on_press(Message::ImportKey),
                            ),
                    ),
            )
            .into()
    }

    fn account_settings(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let accounts = self
            .accounts
            .iter()
            .fold(
                widget::settings::section().title(fl!("accounts")),
                |section, account| {
                    section.add(widget::settings::flex_item(
                        format!("{} — {}", account.title(), account.config.email),
                        widget::row::with_children(vec![
                            widget::button::standard(fl!("edit"))
                                .on_press(Message::EditAccount(account.id))
                                .into(),
                            // Asks first, in the same dialog as the sidebar.
                            widget::button::destructive(fl!("remove-account"))
                                .on_press(Message::AskRemoveAccount(account.id))
                                .into(),
                        ])
                        .spacing(spacing.space_xs),
                    ))
                },
            )
            .add(widget::settings::item_row(vec![
                widget::space::horizontal().into(),
                widget::button::standard(fl!("add-account"))
                    .leading_icon(widget::icon::from_name("list-add-symbolic"))
                    .on_press(Message::OpenAddAccount)
                    .into(),
            ]));
        let mut signature = widget::settings::section().title(fl!("signature"));
        if self.accounts.len() > 1 {
            signature = signature.add(widget::settings::item(
                fl!("account"),
                widget::dropdown(
                    &self.account_labels,
                    Some(self.signature_account),
                    Message::SignatureAccount,
                ),
            ));
        }
        let signature = signature
            .add(
                cosmic::iced::widget::text_editor(&self.signature_editor)
                    .on_action(Message::SignatureEdit)
                    .placeholder(fl!("signature-placeholder"))
                    .padding(cosmic::theme::spacing().space_xs)
                    .height(Length::Fixed(110.0))
                    .class(cosmic::theme::iced::TextEditor::Custom(Box::new(
                        field_style,
                    ))),
            )
            .add(widget::settings::item_row(vec![
                widget::space::horizontal().into(),
                widget::button::standard(fl!("save"))
                    .on_press(Message::SaveSignature)
                    .into(),
            ]));
        // The accounts' other addresses, saved with Enter or the button.
        let aliases = self.accounts.iter().fold(
            widget::settings::section().title(fl!("aliases")),
            |section, account| {
                let id = account.id;
                let edited = self.alias_edits.get(&id);
                let text = edited.cloned().unwrap_or_else(|| {
                    mail_core::compose::format_addresses(&account.config.aliases)
                });
                section.add(
                    widget::column::with_capacity(2)
                        .spacing(spacing.space_xxs)
                        .push(widget::text::body(account.config.email.clone()))
                        .push(
                            widget::row::with_capacity(2)
                                .spacing(spacing.space_xs)
                                .align_y(Alignment::Center)
                                .push(
                                    widget::text_input(fl!("aliases-placeholder"), text)
                                        .on_input(move |t| Message::AliasesEdit(id, t))
                                        .on_submit(move |_| Message::SaveAliases(id))
                                        .width(Length::Fill),
                                )
                                .push(widget::button::standard(fl!("save")).on_press_maybe(
                                    edited.is_some().then_some(Message::SaveAliases(id)),
                                )),
                        ),
                )
            },
        );
        let aliases = widget::column::with_capacity(2)
            .spacing(spacing.space_xxs)
            .push(aliases)
            .push(widget::text::caption(fl!("aliases-hint")));
        widget::column::with_capacity(3)
            .spacing(spacing.space_m)
            .push(accounts)
            .push(aliases)
            .push(signature)
            .into()
    }
}

/// A text box in COSMIC's style: rounded, a thin border that takes the
/// accent colour while typing.
fn field_style(
    theme: &cosmic::Theme,
    status: cosmic::iced::widget::text_editor::Status,
) -> cosmic::iced::widget::text_editor::Style {
    use cosmic::iced::widget::text_editor::Status;
    let cosmic = theme.cosmic();
    let container = cosmic.background(theme.transparent);
    let on: cosmic::iced::Color = container.component.on.into();
    let border = match status {
        Status::Focused { .. } => cosmic::iced::Color::from(cosmic.accent.base),
        Status::Hovered => cosmic::iced::Color { a: 0.6, ..on },
        _ => cosmic::iced::Color::from(container.divider),
    };
    cosmic::iced::widget::text_editor::Style {
        background: cosmic::iced::Color::from(container.base).into(),
        border: cosmic::iced::Border {
            radius: cosmic.corner_radii.radius_s.into(),
            width: 1.0,
            color: border,
        },
        placeholder: cosmic::iced::Color { a: 0.55, ..on },
        value: on,
        selection: cosmic.accent.base.into(),
    }
}

impl App {
    /// Settings as a centred dialog, or the account form (adding or editing
    /// an account) in its place; Settings is back once the form closes.
    pub(super) fn settings_dialog(&self) -> Option<Element<'_, Message>> {
        if let Some(form) = &self.form {
            return Some(account_form_dialog(form));
        }
        if !self.settings_open {
            return None;
        }
        Some(
            widget::dialog()
                .title(fl!("settings"))
                .control(self.settings_view())
                .primary_action(
                    widget::button::suggested(fl!("close")).on_press(Message::CloseSettings),
                )
                .into(),
        )
    }
}

/// Keyboard shortcuts, for the Settings tab: a table per group, each row
/// an action and its keys.
fn shortcuts_list<'a>() -> Element<'a, Message> {
    let (mut mail, composer) = crate::shortcuts::help_rows();
    mail.extend([
        ("Ctrl/Shift+click".to_owned(), fl!("select-all")),
        ("Esc".to_owned(), fl!("close")),
    ]);
    let table = |title: String, rows: Vec<(String, String)>| {
        let mut section = widget::settings::section().title(title);
        for (keys, what) in rows {
            // "J, ↓": one key cap each.
            let mut cell = widget::row::with_capacity(2)
                .spacing(cosmic::theme::spacing().space_xxs)
                .align_y(Alignment::Center);
            for cap in keys.split(", ") {
                cell = cell.push(key_cap(cap.to_owned()));
            }
            section = section.add(widget::settings::item(what, cell));
        }
        section
    };
    widget::column::with_capacity(2)
        .spacing(cosmic::theme::spacing().space_m)
        .push(table(fl!("shortcuts-mail"), mail))
        .push(table(fl!("shortcut-while-writing"), composer))
        .into()
}

/// A key drawn as a small key cap.
fn key_cap<'a>(text: String) -> Element<'a, Message> {
    widget::container(widget::text::caption(text).font(cosmic::font::mono()))
        .padding([2, 6])
        .class(cosmic::theme::Container::custom(|theme| {
            let cosmic = theme.cosmic();
            cosmic::iced::widget::container::Style {
                background: Some(cosmic::iced::Color::from(cosmic.bg_component_color()).into()),
                border: cosmic::iced::Border {
                    radius: 4.0.into(),
                    width: 1.0,
                    color: cosmic.bg_divider().into(),
                },
                ..Default::default()
            }
        }))
        .into()
}

/// Adding or editing an account, as a centred dialog.
fn account_form_dialog(form: &Form) -> Element<'_, Message> {
    let connect = if form.waiting_for_browser() {
        widget::button::suggested(fl!("waiting-for-browser"))
    } else if form.busy {
        widget::button::suggested(fl!("connecting"))
    } else if form.lookup == add_account::Lookup::Searching {
        widget::button::suggested(form.connect_label())
    } else {
        widget::button::suggested(form.connect_label()).on_press(Message::SubmitAccount)
    };
    widget::dialog()
        .title(if form.editing.is_some() {
            fl!("edit-account")
        } else {
            fl!("add-account")
        })
        .control(widget::scrollable(form.view().map(Message::Form)).height(Length::Fixed(460.0)))
        .primary_action(connect)
        .secondary_action(
            widget::button::standard(fl!("cancel")).on_press(Message::CloseAccountForm),
        )
        .into()
}
/// The new-mail sounds to pick from: the setting's value and its name,
/// Postnova's chimes first, then the desktop's own.
pub(super) fn mail_sound_choices() -> Vec<(&'static str, String)> {
    let mut choices: Vec<(&'static str, String)> = crate::sound::MAIL
        .iter()
        .map(|(id, _)| (*id, sound_label(id)))
        .collect();
    choices.push((crate::sound::SYSTEM, fl!("sound-system")));
    choices
}

/// The reminder sounds to pick from, then the desktop's own, then none.
pub(super) fn reminder_sound_choices() -> Vec<(&'static str, String)> {
    let mut choices: Vec<(&'static str, String)> = crate::sound::REMINDERS
        .iter()
        .map(|(id, _)| (*id, sound_label(id)))
        .collect();
    choices.push((crate::sound::SYSTEM, fl!("sound-system")));
    choices.push((crate::sound::OFF, fl!("sound-off")));
    choices
}

fn sound_label(id: &str) -> String {
    match id {
        "rise" => fl!("sound-rise"),
        "glass" => fl!("sound-glass"),
        "arrive" => fl!("sound-arrive"),
        "drop" => fl!("sound-drop"),
        "tap-tap" => fl!("sound-tap-tap"),
        "fall" => fl!("sound-fall"),
        "warm" => fl!("sound-warm"),
        "sparkle" => fl!("sound-sparkle"),
        "breeze" => fl!("sound-breeze"),
        "ding-dong" => fl!("sound-ding-dong"),
        "three-bells" => fl!("sound-three-bells"),
        "gather" => fl!("sound-gather"),
        "gong" => fl!("sound-gong"),
        "glow" => fl!("sound-glow"),
        "steps" => fl!("sound-steps"),
        "heads-up" => fl!("sound-heads-up"),
        "wind-chime" => fl!("sound-wind-chime"),
        "pulse" => fl!("sound-pulse"),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_has_a_name_and_the_defaults_are_offered() {
        let mail = mail_sound_choices();
        let reminders = reminder_sound_choices();
        for (id, label) in mail.iter().chain(&reminders) {
            assert_ne!(label, id, "no name for the sound {id}");
        }
        let defaults = crate::settings::Settings::default();
        assert!(mail.iter().any(|(id, _)| *id == defaults.mail_sound));
        assert!(
            reminders
                .iter()
                .any(|(id, _)| *id == defaults.reminder_sound)
        );
    }
}
