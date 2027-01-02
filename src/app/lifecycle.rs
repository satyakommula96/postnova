// SPDX-License-Identifier: GPL-3.0-only

//! App-wide events: the mail service's news, windows, the tour, notifications and links.

use super::*;

/// The account syncs again (or is gone): its error goes, unless the notice
/// is about something else by now.
pub(super) fn sync_recovered(
    notice: &mut Option<String>,
    errors: &mut HashMap<AccountId, String>,
    id: AccountId,
) {
    if let Some(error) = errors.remove(&id)
        && notice.as_ref() == Some(&error)
    {
        *notice = None;
    }
}

impl App {
    pub(super) fn on_core(&mut self, event: Event) -> Task<Message> {
        tracing::debug!(?event, "core event");
        match event {
            Event::SyncStarted(id) => {
                *self.syncing.entry(id).or_default() += 1;
            }
            Event::SyncStopped(id) => {
                self.sync_ended(id);
            }
            Event::SyncFinished(id) => {
                self.sync_ended(id);
                sync_recovered(&mut self.notice, &mut self.sync_errors, id);
                self.came_online(id);
            }
            Event::SyncOffline(id) => {
                self.sync_ended(id);
                return self.went_offline(id);
            }
            Event::Reached(id) => return self.on_reached(id),
            Event::SyncFailed(id, error) => {
                self.sync_ended(id);
                // The server answered, so not offline: the error is
                // shown instead of a bar promising retries.
                self.came_online(id);
                let name = self
                    .accounts
                    .iter()
                    .find(|a| a.id == id)
                    .map(|a| a.config.email.clone());
                let notice = format!("{}: {error}", name.unwrap_or_default());
                self.sync_errors.insert(id, notice.clone());
                self.notice = Some(notice);
            }
            Event::OutboxChanged => self.reload_outbox(),
            Event::ContactsChanged(_) => {
                self.photos.clear();
                self.photos_requested.clear();
                if self.drawer == Some(Drawer::Contacts) {
                    return Task::batch([self.load_photos(), self.load_contacts()]);
                }
                return self.load_photos();
            }
            Event::Backfill(_, folder, have, total) => {
                self.backfill = (have < total).then_some((folder, have, total));
            }
            Event::OutboxSent(account, subject) => {
                self.reload_outbox();
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!(
                        "scheduled-sent",
                        subject = subject
                    )))
                    .map(cosmic::Action::App);
                let sync = cosmic::Application::update(self, Message::SyncAccount(account));
                return Task::batch([toast, sync]);
            }
            Event::MailboxChanged(_) => {
                self.reload();
                if let Ok(service) = &self.service {
                    self.pending_changes = service.pending_count().unwrap_or_default();
                }
                return self.load_missing_bodies();
            }
            Event::NewMail(account, messages) => {
                self.reload();
                let messages = self.worth_announcing(messages);
                if messages.is_empty() {
                    return Task::none();
                }
                let Some(account) = self.accounts.iter().find(|a| a.id == account) else {
                    return Task::none();
                };
                if self.settings.notification_sound {
                    crate::sound::play_new_mail(&self.settings.mail_sound);
                }
                if !self.settings.notifications {
                    return Task::none();
                }
                return Task::batch(crate::notifications::new_mail(account, &messages));
            }
        }
        Task::none()
    }

    /// Recording: plays scene `scene` and, after its time, the next; after
    /// the last, quits (frames are taken all the while, see `Message::Frame`).
    pub(super) fn on_scene(&mut self, scene: usize) -> Task<Message> {
        use crate::screenshots::{SCENES, Scene};
        let Some(&(what, hold)) = SCENES.get(scene) else {
            // A moment for the last frames to be written.
            return cosmic::task::future(async {
                tokio::time::sleep(Duration::from_millis(400)).await;
                Message::Quit
            });
        };
        let update = |app: &mut Self, message| cosmic::Application::update(app, message);
        let show = match what {
            Scene::Inbox => Task::none(),
            Scene::Open(subject, fit) => {
                match self
                    .messages
                    .iter()
                    .find(|m| m.subject.contains(subject))
                    .map(|m| m.id)
                {
                    Some(id) => {
                        if fit {
                            self.fit_width.insert(id);
                        }
                        update(self, Message::Open(id))
                    }
                    None => {
                        tracing::warn!(subject, "recording: message not found");
                        Task::none()
                    }
                }
            }
            Scene::Chat(on) => update(self, Message::SetChatView(on)),
            Scene::Search(query) => update(self, Message::Search(query.to_owned())),
            Scene::Folders => update(self, Message::ToggleSidebar),
            Scene::Month | Scene::Week | Scene::Day => {
                let view = match what {
                    Scene::Week => super::calendar::CalView::Week,
                    Scene::Day => super::calendar::CalView::Day,
                    _ => super::calendar::CalView::Month,
                };
                Task::batch([
                    update(self, Message::ShowSection(super::Section::Calendar)),
                    update(self, Message::Calendar(super::calendar::CalMsg::View(view))),
                ])
            }
            Scene::Contacts => Task::batch([
                update(self, Message::ShowSection(super::Section::Mail)),
                update(self, Message::OpenContacts),
            ]),
            Scene::FindContact(text) => update(self, Message::ContactsFilter(text.to_owned())),
        };
        let next = cosmic::task::future(async move {
            tokio::time::sleep(Duration::from_millis(hold)).await;
            Message::Scene(scene + 1)
        });
        Task::batch([show, next])
    }

    pub(super) fn on_tour(&mut self, step: usize) -> Task<Message> {
        use crate::screenshots::{SETTLE, TOUR};
        let Some((what, _)) = TOUR.get(step) else {
            return cosmic::iced::exit();
        };
        let show = match *what {
            crate::screenshots::Step::Contacts => Task::batch([
                cosmic::Application::update(self, Message::ShowSection(super::Section::Mail)),
                cosmic::Application::update(self, Message::OpenContacts),
            ]),
            crate::screenshots::Step::Calendar => {
                cosmic::Application::update(self, Message::ShowSection(super::Section::Calendar))
            }
            crate::screenshots::Step::Open { subject, fit } => {
                let found = self
                    .messages
                    .iter()
                    .find(|m| m.subject.contains(subject))
                    .map(|m| m.id);
                match found {
                    Some(id) => {
                        self.composer = None;
                        if fit {
                            self.fit_width.insert(id);
                        }
                        cosmic::Application::update(self, Message::Open(id))
                    }
                    None => {
                        tracing::warn!(subject, "screenshot tour: message not found");
                        Task::none()
                    }
                }
            }
        };
        let shot = cosmic::task::future(async move {
            tokio::time::sleep(SETTLE).await;
            Message::TourShot(step)
        });
        Task::batch([show, shot])
    }

    pub(super) fn on_pointer_moved(&mut self, x: f32) -> Task<Message> {
        let x = x - self.rail_width();
        let sidebar = self.folders_width();
        match self.resizing {
            Some(Splitter::Sidebar) => {
                self.settings.sidebar_width = x.clamp(SIDEBAR_RANGE.0, SIDEBAR_RANGE.1);
            }
            Some(Splitter::List) => {
                let max = (self.window_width - sidebar - SPLITTER - READER_MIN).max(LIST_MIN);
                self.settings.list_width = (x - sidebar).clamp(LIST_MIN, max);
            }
            None => {}
        }
        Task::none()
    }

    pub(super) fn on_open_settings(&mut self) -> Task<Message> {
        // From the menu: the settings themselves, not About or
        // the shortcuts last looked at (those open their own tab).
        if matches!(
            self.settings_tab,
            settings_page::SettingsTab::About | settings_page::SettingsTab::Shortcuts
        ) {
            self.settings_tab = settings_page::SettingsTab::General;
        }
        self.load_signature_editor();
        self.alias_edits.clear();
        self.drawer = None;
        self.form = None;
        self.settings_open = true;
        self.spelling.find_languages();
        // A dialog: the side panel (outbox, account form) closes.
        self.core.set_show_context(false);
        Task::none()
    }

    pub(super) fn on_window_closed(&mut self, id: cosmic::iced::window::Id) -> Task<Message> {
        if self.composer_window == Some(id) {
            // Closing it keeps the message: it goes back to the
            // main window.
            self.composer_window = None;
            self.composer_docked = true;
            self.composer_popped = false;
            if let Some(composer) = &mut self.composer {
                composer.windowed = false;
            }
            return match self.core.main_window_id() {
                Some(main) => cosmic::iced::window::gain_focus(main),
                None => self.show_window(),
            };
        }
        if self.core.main_window_id() != Some(id) {
            return Task::none();
        }
        if !self.settings.run_in_background {
            // Forgotten first, so a failed send can open a new one.
            self.forget_window();
            return self.quit();
        }
        self.hide_window()
    }

    pub(super) fn on_set_run_in_background(&mut self, on: bool) -> Task<Message> {
        self.settings.run_in_background = on;
        self.settings.save();
        if !on && let Err(e) = crate::background::set_start_at_login(false) {
            tracing::warn!("could not remove the autostart entry: {e}");
        }
        if !on && crate::background::in_flatpak() {
            return cosmic::task::future(async {
                Message::Done(crate::background::request_portal_autostart(false).await)
            });
        }
        Task::none()
    }

    pub(super) fn on_open_link(&mut self, url: String) -> Task<Message> {
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("https://")
            || lower.starts_with("http://")
            || lower.starts_with("mailto:")
        {
            tracing::debug!("opening link in browser");
            // Without the parameters that only tell the sender who clicked.
            let url = mail_core::links::clean(&url);
            // Not here: it waits a moment to see whether the browser
            // starts, and the window could not respond meanwhile.
            std::thread::spawn(move || {
                if let Err(e) = open::that_detached(&url) {
                    tracing::warn!("could not open link: {e}");
                }
            });
        }
        Task::none()
    }

    pub(super) fn on_notification_reply(
        &mut self,
        account: AccountId,
        folder: FolderId,
        id: MessageId,
    ) -> Task<Message> {
        // Open the message (and the window), then reply to it.
        let open = cosmic::Application::update(
            self,
            Message::NotificationClicked(account, folder, Some(id)),
        );
        let reply = cosmic::Application::update(
            self,
            Message::Compose(ComposeKind::Reply(id, ReplyKind::Sender)),
        );
        Task::batch([open, reply])
    }

    pub(super) fn on_notification_clicked(
        &mut self,
        account: AccountId,
        folder: FolderId,
        message: Option<MessageId>,
    ) -> Task<Message> {
        tracing::debug!(account, folder, ?message, "notification clicked");
        // Show the folder the mail arrived in, then the message.
        self.search.clear();
        let in_inbox = self.roles.get(&folder) == Some(&FolderRole::Inbox);
        self.active = match self.inbox_of(account) {
            _ if !in_inbox && self.folder_exists(folder) => Mailbox::Folder(folder),
            Some(inbox) if self.accounts.len() == 1 => Mailbox::Folder(inbox),
            _ => Mailbox::Combined(FolderRole::Inbox),
        };
        self.reload_messages();
        let focus = match self.core.main_window_id() {
            Some(id) => cosmic::iced::window::gain_focus(id),
            None => self.show_window(),
        };
        let open = match message {
            Some(id) => cosmic::Application::update(self, Message::Open(id)),
            None => Task::none(),
        };
        Task::batch([focus, open])
    }
}

#[cfg(test)]
mod tests {
    use super::{HashMap, sync_recovered};

    #[test]
    fn an_account_syncing_again_takes_only_its_own_error_away() {
        let mut errors = HashMap::from([(1, "a: refused".to_owned()), (2, "b: refused".into())]);
        let mut notice = Some("b: refused".to_owned());
        sync_recovered(&mut notice, &mut errors, 1);
        assert_eq!(notice.as_deref(), Some("b: refused"), "another account's");
        sync_recovered(&mut notice, &mut errors, 2);
        assert_eq!(notice, None);
        notice = Some("Could not delete".into());
        sync_recovered(&mut notice, &mut errors, 2);
        assert!(notice.is_some(), "about something else");
    }
}
