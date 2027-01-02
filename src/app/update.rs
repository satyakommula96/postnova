// SPDX-License-Identifier: GPL-3.0-only

//! Where each message goes: small changes are made here, larger ones by the `on_*` handlers in the topical modules.

use super::*;

impl App {
    /// One sync of the account ended, however it went.
    pub(super) fn sync_ended(&mut self, id: AccountId) {
        if let Some(count) = self.syncing.get_mut(&id) {
            *count -= 1;
            if *count == 0 {
                self.syncing.remove(&id);
            }
        }
    }

    pub(super) fn update_inner(&mut self, message: Message) -> Task<Message> {
        // What shows the mail brings it back from the calendar.
        if self.section == Section::Calendar
            && matches!(
                message,
                Message::Compose(_)
                    | Message::ComposeFrom(_)
                    | Message::ComposeTo(_)
                    | Message::Open(_)
                    | Message::SelectMailbox(_)
                    | Message::NotificationClicked(..)
            )
        {
            let _ = self.show_section(Section::Mail);
        }
        match message {
            Message::ShowSection(section) => return self.show_section(section),
            Message::Calendar(msg) => return self.on_calendar(msg),
            Message::Reminders(msg) => return self.on_reminder(msg),
            Message::SetMeetingReminders(on) => {
                self.settings.meeting_reminders = on;
                self.settings.save();
                return self.fetch_upcoming(true);
            }
            Message::SetWeekStartsSunday(on) => {
                self.settings.week_starts_sunday = on;
                self.settings.save();
                // The month views cover other days now.
                return self.on_calendar(CalMsg::Refresh);
            }
            Message::Core(event) => return self.on_core(event),
            Message::Refresh => return self.sync_all(),
            Message::Compose(_) if self.accounts.is_empty() => return self.needs_account(),
            Message::Compose(kind) => {
                // A message being written is kept as a draft.
                let save = self.save_replaced_composer();
                self.open_composer(kind, false);
                return save;
            }
            Message::ComposeFrom(kind) => {
                let save = self.save_replaced_composer();
                self.open_composer(kind, true);
                return save;
            }
            Message::Composer(composer::Msg::Discard) => return self.on_discard(),
            Message::Composer(composer::Msg::SaveDraft) => return self.save_draft(true),
            Message::Composer(composer::Msg::ImportKey) | Message::ImportKey => {
                return cosmic::task::future(async move {
                    Message::ImportKeyData(pick_key_file().await)
                });
            }
            Message::ImportKeyAttachment(id, index) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                let file = service
                    .attachment(id, index)
                    .map(|(name, _, data)| (name, data))
                    .map_err(|e| e.to_string());
                return cosmic::Application::update(self, Message::ImportKeyData(Some(file)));
            }
            Message::ImportKeyData(file) => return self.on_import_key_data(file),
            Message::KeyImported(result) => return self.on_key_imported(result),
            Message::Composer(composer::Msg::Attach) => {
                return cosmic::task::future(
                    async move { Message::FilesAttached(pick_files().await) },
                );
            }
            Message::Composer(composer::Msg::FilesDropped(list)) => {
                let paths = dropped_paths(&String::from_utf8_lossy(&list));
                return cosmic::task::future(async move {
                    Message::FilesAttached(read_files(paths).await)
                });
            }
            Message::SaveEml(id) => return self.on_save_eml(id),
            Message::MakePdf(id, purpose) => return self.on_make_pdf(id, purpose),
            Message::Snooze(id, until) => return self.on_snooze(id, until),
            Message::Unsnooze(id) => {
                if let Ok(service) = &self.service
                    && let Err(e) = service.unsnooze(id)
                {
                    tracing::warn!("could not unsnooze: {e}");
                }
            }
            Message::SnoozeTick => return self.on_snooze_tick(),
            Message::BlockSender(pattern) => return self.on_block_sender(pattern),
            Message::UnblockSender(pattern) => {
                if let Ok(service) = &self.service {
                    if let Err(e) = service.unblock_sender(&pattern) {
                        tracing::warn!("could not unblock: {e}");
                    }
                    self.blocked = service.blocked_senders().unwrap_or_default();
                    // The servers' filters follow.
                    let service = service.clone();
                    return cosmic::task::future(async move {
                        service.sync_filters().await;
                        Message::FiltersSynced
                    });
                }
            }
            Message::FiltersSynced => {}
            Message::Rule(msg) => return self.on_rule(msg),
            Message::SenderBlocked(pattern, result) => {
                if let Ok(service) = &self.service {
                    self.blocked = service.blocked_senders().unwrap_or_default();
                }
                let text = match result {
                    Ok(moved) => fl!("sender-blocked", who = pattern, count = moved),
                    Err(e) => fl!("block-failed", error = e),
                };
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(text))
                    .map(cosmic::Action::App);
            }
            Message::DragAttachment(id, index, path) => self.on_drag_attachment(id, index, &path),
            Message::FilesAttached(result) => match (result, &mut self.composer) {
                (Ok(files), Some(composer)) => {
                    tracing::debug!(count = files.len(), "files attached");
                    composer.add_attachments(files);
                }
                (Err(e), Some(composer)) => composer.error = Some(e),
                _ => {}
            },
            Message::AutoSave(generation) => {
                if generation == self.compose_gen
                    && self
                        .composer
                        .as_ref()
                        .is_some_and(|c| c.dirty && !c.saving && !c.sending && !c.is_blank())
                {
                    return self.save_draft(false);
                }
            }
            Message::DraftSaved(id, result, manual) => {
                return self.on_draft_saved(id, result, manual);
            }
            Message::EditDraft(summary, result) => return self.on_edit_draft(summary, result),
            Message::Composer(composer::Msg::CopyAddress(address)) => {
                return cosmic::Application::update(self, Message::CopyAddress(address));
            }
            Message::Composer(composer::Msg::Send) => return self.on_send(),
            Message::Composer(composer::Msg::SendAnyway) => return self.on_send_anyway(),
            Message::SendNow(generation) => return self.send_outgoing(generation),
            Message::Composer(composer::Msg::PopOut) => {
                self.composer_docked = false;
                self.composer_popped = true;
            }
            Message::Composer(composer::Msg::SendAt(at)) => return self.on_send_at(at),
            Message::OpenOutbox => {
                self.reload_outbox();
                self.form = None;
                self.settings_open = false;
                self.drawer = Some(Drawer::Outbox);
                self.core.set_show_context(true);
            }
            Message::OpenContacts => {
                self.form = None;
                self.settings_open = false;
                self.drawer = Some(Drawer::Contacts);
                self.core.set_show_context(true);
                return self.load_contacts();
            }
            Message::ContactsLoaded(result) => {
                self.contacts = Some(result);
                return self.load_contact_photos();
            }
            Message::ContactsFilter(filter) => self.contacts_filter = filter,
            Message::ShowMailWith(email) => {
                self.drawer = None;
                self.core.set_show_context(false);
                if self.core.is_condensed() {
                    self.show_sidebar = false;
                }
                return cosmic::Application::update(self, Message::Search(email));
            }
            Message::RemoveCancelled(id) => return self.on_remove_cancelled(id),
            Message::CancelledRemoved(id, result) => {
                return self.on_cancelled_removed(id, result);
            }
            Message::OutboxSendNow(id) => {
                if let Ok(service) = &self.service
                    && let Err(e) = service.send_queued_now(id)
                {
                    self.notice = Some(e.to_string());
                }
            }
            Message::OutboxCancel(id) => {
                if let Ok(service) = &self.service
                    && let Err(e) = service.unqueue(id)
                {
                    self.notice = Some(e.to_string());
                }
                self.reload_outbox();
            }
            Message::OutboxEdit(id) => return self.on_outbox_edit(id),
            Message::UndoSend(generation) => return self.on_undo_send(generation),
            Message::Tour(step) => return self.on_tour(step),
            Message::TourShot(step) => {
                let Some(id) = self.core.main_window_id() else {
                    return cosmic::iced::exit();
                };

                return cosmic::iced::window::screenshot(id)
                    .map(move |shot| cosmic::Action::App(Message::TourSaved(step, shot)));
            }
            Message::Scene(scene) => return self.on_scene(scene),
            Message::Frame => {
                let Some(id) = self.core.main_window_id() else {
                    return cosmic::iced::exit();
                };
                return cosmic::iced::window::screenshot(id)
                    .map(|shot| cosmic::Action::App(Message::FrameSaved(shot)));
            }
            Message::FrameSaved(shot) => {
                crate::screenshots::save_frame(shot);
                return cosmic::task::future(async {
                    tokio::time::sleep(crate::screenshots::FRAME_EVERY).await;
                    Message::Frame
                });
            }
            Message::TourSaved(step, shot) => {
                if let Some((_, file)) = crate::screenshots::TOUR.get(step) {
                    match crate::screenshots::save(&shot, file) {
                        Ok(path) => tracing::info!(path = %path.display(), "screenshot saved"),
                        Err(e) => tracing::warn!("screenshot not saved: {e}"),
                    }
                }
                return cosmic::Application::update(self, Message::Tour(step + 1));
            }
            Message::KeysChecked(check, note) => {
                if self.key_check_pending.as_ref() == Some(&check) {
                    self.key_check_pending = None;
                }
                // Only the answer for the message as it still stands.
                if let Some(composer) = &mut self.composer
                    && key_check(&self.accounts, composer).as_ref() == Some(&check)
                {
                    composer.key_note = Some(note);
                }
            }
            Message::Composer(msg) => return self.on_composer(msg),
            Message::Sent(generation, result) => return self.on_sent(generation, result),
            Message::CloseToast(id) => self.toasts.remove(id),
            Message::SearchServer => return self.on_search_server(),
            Message::ServerSearchDone(result) => return self.on_server_search_done(result),
            Message::SelectMailbox(mailbox) => {
                self.active = mailbox;
                self.search.clear();
                self.selected = None;
                self.composer = None;
                self.clear_reader();
                if self.core.is_condensed() {
                    self.show_sidebar = false;
                }
                return self.load_messages();
            }
            Message::ListLoaded(generation, list) => self.list_loaded(generation, list),
            Message::ToggleAccount(id) => {
                // With several accounts, which are open is remembered (they
                // start folded); a single account's folders start shown.
                if self.accounts.len() > 1 {
                    let open = &mut self.settings.open_accounts;
                    match open.iter().position(|a| *a == id) {
                        Some(i) => {
                            open.remove(i);
                        }
                        None => open.push(id),
                    }
                    self.settings.save();
                } else if !self.collapsed.remove(&id) {
                    self.collapsed.insert(id);
                }
            }
            Message::FolderFilter(text) => self.folder_filter = text,
            Message::ToggleSidebar => {
                self.show_sidebar = !self.show_sidebar;
                // On a narrow window the folders take the whole page for a
                // moment; only the wide layout's choice is kept.
                if !self.core.is_condensed() {
                    self.settings.folders_collapsed = !self.show_sidebar;
                    self.settings.save();
                }
                return self.settle_width_later();
            }
            Message::LoadImages(id) => {
                tracing::info!(message = id, "remote images allowed for this message");
                self.remote_allowed.insert(id);
            }
            Message::OpenAttachment(id, index) => return self.on_open_attachment(id, index),
            Message::SaveAttachment(id, index) => return self.on_save_attachment(id, index),
            Message::PreviewLoaded(id, index, preview) => {
                self.previews.insert((id, index), preview);
            }
            Message::PreviewPdf(id, index) => return self.on_preview_pdf(id, index),
            Message::AskUnsubscribe(id) => self.confirm_unsubscribe = Some(id),
            Message::Unsubscribe(id) => {
                self.confirm_unsubscribe = None;
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    Message::Unsubscribed(service.unsubscribe(id).await.map_err(|e| e.to_string()))
                });
            }
            Message::Unsubscribed(result) => return self.on_unsubscribed(result),
            Message::ToggleSelectText(id) => {
                if self.select_text.remove(&id).is_none() {
                    self.show_selectable(id);
                }
            }
            Message::SelectTextAction(id, action) => {
                // Read-only: selection, movement and copy, never edits.
                if !action.is_edit()
                    && let Some(editor) = self.select_text.get_mut(&id)
                {
                    editor.perform(action);
                }
            }
            Message::CopyText(id) => {
                if let Some(text) = self.message_text(id) {
                    let toast = self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("text-copied")))
                        .map(cosmic::Action::App);
                    return Task::batch([cosmic::iced::clipboard::write(text), toast]);
                }
            }
            Message::ToggleQuoted(id) => {
                if !self.show_quoted.remove(&id) {
                    self.show_quoted.insert(id);
                }
                // Rendered again with or without the quoted part.
                self.pages.remove(&id);
            }
            Message::ToggleActualSize(id) => {
                if !self.fit_width.remove(&id) {
                    self.fit_width.insert(id);
                }
            }
            Message::OpenInBrowser(id) => return self.on_open_in_browser(id),
            Message::ToggleSimpleView(id) => {
                if !self.simple_view.remove(&id) {
                    self.simple_view.insert(id);
                }
            }
            Message::PageHover(id, point) => return self.on_page_hover(id, point),
            Message::HoverLink(id, on_link) => {
                self.link_probe.0 = false;
                self.on_link = (on_link && self.hover.is_some_and(|(h, _)| h == id)).then_some(id);
                if std::mem::take(&mut self.link_probe.1) {
                    return self.probe_link();
                }
            }
            Message::PageSelected(id, generation, result) => {
                return self.on_page_selected(id, generation, result);
            }
            Message::CopySelection => {
                let Some(text) = self.page_select.as_ref().and_then(|s| s.text.clone()) else {
                    return Task::none();
                };
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("text-copied")))
                    .map(cosmic::Action::App);
                return Task::batch([cosmic::iced::clipboard::write(text), toast]);
            }
            Message::PageClick(id) => return self.on_page_press(id),
            Message::PageLeave(id) => return self.on_page_leave(id),
            Message::SelectText(id) => self.show_selectable(id),
            Message::PageRightClick(id)
                if self
                    .page_select
                    .as_ref()
                    .is_some_and(|s| s.id == id && s.text.is_some()) =>
            {
                return cosmic::Application::update(self, Message::CopySelection);
            }
            Message::PageRightClick(id) => return self.on_page_right_click(id),
            Message::LinkToCopy(id, link) => return self.on_link_to_copy(id, link),
            Message::SubjectHover(point) => return self.on_subject_hover(point),
            Message::SubjectPress(subject) => {
                self.subject_press = Some((subject, self.subject_hover));
            }
            Message::SubjectLeave => self.subject_press = None,
            Message::SelectSubject(subject) => {
                let content = cosmic::iced::widget::text_editor::Content::with_text(&subject);
                self.subject_select = Some((subject, content));
            }
            Message::SubjectDone => self.subject_select = None,
            Message::SubjectAction(action) => {
                // Read-only: selection, movement and copy, never edits.
                if !action.is_edit()
                    && let Some((_, content)) = &mut self.subject_select
                {
                    content.perform(action);
                }
            }
            Message::PageRelease(id) => return self.on_page_release(id),
            Message::PageRendered(id, options, result) => {
                return self.on_page_rendered(id, options, result);
            }
            Message::PageSeen(id, seen) => {
                if let Some(PageState::Ready(page)) = self.pages.get_mut(&id) {
                    page.look_at(seen);
                }
            }
            Message::PageStrips(id, generation, result) => {
                return self.on_page_strips(id, generation, result);
            }
            Message::WindowOpened(id, width) => {
                let scale = cosmic::iced::window::scale_factor(id)
                    .map(move |scale| cosmic::Action::App(Message::DisplayScale(id, scale)));
                return Task::batch([self.update_inner(Message::WindowResized(id, width)), scale]);
            }
            Message::DisplayScale(id, scale) => {
                // Painting follows the main window; pages re-render when
                // their options change.
                if self.core.main_window_id() == Some(id) && scale.is_finite() && scale > 0.0 {
                    tracing::debug!(scale, "display scale");
                    self.display_scale = scale;
                }
            }
            Message::WindowResized(id, width) => {
                // The composer's window does not shape the main layout.
                if self.core.main_window_id() != Some(id) {
                    if self.composer_window == Some(id) {
                        tracing::debug!(width, "composer window shown");
                    }
                    return Task::none();
                }
                self.window_width = width;
                return self.settle_width_later();
            }
            Message::SetComposerWindow(on) => {
                self.settings.composer_window = on;
                self.settings.save();
                // Applies to the next message; an open one stays put.
                self.composer_docked = true;
            }
            Message::SetSpelling(index) => self.on_set_spelling(index),
            Message::SpellingLoaded(choice, checker) => self.on_spelling_loaded(choice, checker),
            Message::SettleWidth(generation) => {
                if generation == self.width_gen && self.resizing.is_none() {
                    self.settling = false;
                    self.render_width = self.reader_width();
                }
            }
            Message::ToggleRecipients(id) => {
                if !self.recipients_open.remove(&id) {
                    self.recipients_open.insert(id);
                }
            }
            Message::StartResize(which) => self.resizing = Some(which),
            Message::PointerMoved(x) => return self.on_pointer_moved(x),
            Message::EndResize => {
                if self.resizing.take().is_some() {
                    self.settings.save();
                    return self.settle_width_later();
                }
            }
            Message::CopyCode(code) => {
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("code-copied")))
                    .map(cosmic::Action::App);
                return Task::batch([cosmic::iced::clipboard::write(code), toast]);
            }
            Message::ToggleFilters => self.show_filters = !self.show_filters,
            Message::TrustImages(who, domain) => return self.on_trust_images(who, domain),
            Message::ForgetTrustedImages => {
                self.settings.trusted_image_senders.clear();
                self.settings.trusted_image_domains.clear();
                self.settings.save();
            }
            Message::SetFilter(filter) => {
                self.list_filter = filter;
                self.reload_messages();
            }
            Message::SetChatView(on) => return self.on_set_chat_view(on),
            Message::SetRailLabels(on) => {
                self.settings.rail_labels = on;
                self.settings.save();
                // The reader has more or less room.
                return self.settle_width_later();
            }
            Message::SetCompactList(on) => {
                self.settings.compact_list = on;
                self.settings.save();
            }
            Message::OpenInTab(id) => return self.on_open_in_tab(id),
            Message::CloseTab(id) => return self.close_tab(id),
            Message::SetSenderLogos(on) => {
                self.settings.sender_logos = on;
                self.settings.save();
            }
            Message::SetAttachmentPreviews(on) => {
                self.settings.attachment_previews = on;
                self.settings.save();
                return self.load_previews();
            }
            Message::PhotoLoaded(email, pixels) => {
                if let Some(pixels) = pixels {
                    let size = crate::logos::SIZE;
                    self.photos
                        .insert(email, widget::image::Handle::from_rgba(size, size, pixels));
                }
            }
            Message::LogoLoaded(domain, pixels) => {
                if let Some(pixels) = pixels {
                    let size = crate::logos::SIZE;
                    self.logos
                        .insert(domain, widget::image::Handle::from_rgba(size, size, pixels));
                }
            }
            Message::SetRemoteImages(i) => {
                self.settings.remote_images = crate::settings::RemoteImages::ALL[i.min(2)];
                self.settings.save();
                // The next message was made ready under the old choice.
                self.ahead = None;
            }
            Message::SetEmailTheme(i) => {
                self.settings.email_theme = crate::settings::EmailTheme::ALL[i.min(2)];
                self.settings.save();
            }
            Message::Shortcut(shortcut) => return self.run_shortcut(shortcut),
            Message::CloseReader => {
                if let Some(id) = self.selected
                    && self.tabs.len() > 1
                {
                    return self.close_tab(id);
                }
                self.tabs.clear();
                self.tabs_shown = false;
                self.selected = None;
                self.clear_reader();
            }
            Message::Step(delta) => return self.on_step(delta),
            Message::Search(query) => {
                self.search = query;
                self.search_gen += 1;
                let generation = self.search_gen;
                return cosmic::task::future(async move {
                    tokio::time::sleep(SEARCH_DEBOUNCE).await;
                    Message::RunSearch(generation)
                });
            }
            Message::RunSearch(generation) => {
                if generation == self.search_gen {
                    self.selected = None;
                    self.clear_reader();
                    self.reload_messages();
                }
            }
            Message::SignatureAccount(i) => {
                self.signature_account = i;
                self.load_signature_editor();
            }
            Message::AliasesEdit(account, text) => {
                self.alias_edits.insert(account, text);
            }
            Message::SaveAliases(account) => return self.on_save_aliases(account),
            Message::SignatureEdit(action) => self.signature_editor.perform(action),
            Message::SaveSignature => return self.on_save_signature(),
            Message::Quit => return self.quit(),
            Message::QuickReplyEdit(text) => self.quick_reply = text,
            Message::RetrySync(generation) => return self.on_retry_sync(generation),
            Message::RetryNow | Message::Resumed => return self.reconnect(),
            Message::QuickReplySend => return self.on_quick_reply_send(),
            Message::ToggleMessageTheme(id) => {
                // First press: the other way from the setting; second: back.
                if self.dark_override.remove(&id).is_none() {
                    let dark = self.settings.email_theme.dark(cosmic::theme::is_dark());
                    self.dark_override.insert(id, !dark);
                }
            }
            Message::SettingsTab(tab) => self.settings_tab = tab,
            Message::ToggleNotifyFolders => self.notify_folders_open = !self.notify_folders_open,
            Message::OpenHelp => {
                let task = cosmic::Application::update(self, Message::OpenSettings);
                self.settings_tab = settings_page::SettingsTab::Shortcuts;
                return task;
            }
            Message::OpenSettings => return self.on_open_settings(),
            Message::CloseRequested(id) => return cosmic::iced::window::close(id),
            Message::WindowClosed(id) => return self.on_window_closed(id),
            Message::RespondInvite(id, status) => return self.on_respond_invite(id, status),
            Message::InviteAnswered(id, status, result) => {
                return self.on_invite_answered(id, status, result);
            }
            Message::Unlocked(id, result) => return self.on_unlocked(id, result),
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
            Message::CopyAddress(address) => {
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("address-copied")))
                    .map(cosmic::Action::App);
                return Task::batch([cosmic::iced::clipboard::write(address), toast]);
            }
            Message::ComposeTo(address) => {
                return self.compose_mailto(&format!("mailto:{address}"));
            }
            Message::SetNotifyFolder(folder, on) => {
                self.settings.notify_folders.retain(|f| *f != folder);
                if on {
                    self.settings.notify_folders.push(folder);
                }
                self.settings.save();
            }
            Message::SetRunInBackground(on) => return self.on_set_run_in_background(on),
            Message::SetStartAtLogin(on) => {
                if let Err(e) = crate::background::set_start_at_login(on) {
                    tracing::warn!("could not change the autostart entry: {e}");
                    self.notice = Some(e.to_string());
                }
                if crate::background::in_flatpak() {
                    return cosmic::task::future(async move {
                        Message::Done(crate::background::request_portal_autostart(on).await)
                    });
                }
            }
            Message::SetNotifications(on) => {
                self.settings.notifications = on;
                self.settings.save();
            }
            Message::SetNotificationSound(on) => {
                self.settings.notification_sound = on;
                self.settings.save();
                if on {
                    crate::sound::play_new_mail(&self.settings.mail_sound);
                }
            }
            Message::SetMailSound(index) => {
                if let Some((id, _)) = super::settings_page::mail_sound_choices().get(index) {
                    self.settings.mail_sound = (*id).to_owned();
                    self.settings.save();
                    // Heard once, to know what was picked.
                    crate::sound::play_new_mail(id);
                }
            }
            Message::SetReminderSound(index) => {
                if let Some((id, _)) = super::settings_page::reminder_sound_choices().get(index) {
                    self.settings.reminder_sound = (*id).to_owned();
                    self.settings.save();
                    crate::sound::play_reminder(id);
                }
            }
            Message::Done(result) => {
                if let Err(e) = result {
                    tracing::warn!("action failed: {e}");
                    // Put back anything optimistically removed from the list.
                    self.reload();
                    self.notice = Some(e);
                }
            }
            Message::Open(id) => return self.on_open(id),
            Message::ToggleThread(head) => {
                if self.threads.remove(&head).is_none() {
                    let tree = self.thread_tree(head);
                    self.threads.insert(head, tree);
                }
            }
            Message::OpenInThread(id) => {
                let open = self.on_open(id);
                self.tree_focus = Some(id);
                return Task::batch([open, self.load_body(id)]);
            }
            Message::SetConversationTree(on) => {
                self.settings.conversation_tree = on;
                self.settings.save();
                if !on {
                    self.threads.clear();
                    self.tree_focus = None;
                }
            }
            Message::ToggleExpand(id) => {
                if !self.expanded.remove(&id) {
                    self.expanded.insert(id);
                    return self.load_body(id);
                }
            }
            Message::BodiesLoaded(bodies) => {
                for body in bodies {
                    if self.conversation.iter().any(|m| m.id == body.id)
                        && !self.bodies.contains_key(&body.id)
                    {
                        self.bodies.insert(body.id, BodyState::loaded(body));
                    }
                }
            }
            Message::BodyLoaded(id, result) => return self.on_body_loaded(id, result),
            Message::SetUnread(id, unread) => return self.set_unread(id, unread),
            Message::SetFlagged(id, flagged) => return self.on_set_flagged(id, flagged),
            Message::OpenAddAccount => {
                self.form = Some(Form::default());
            }
            Message::OpenAddAccountWith(choice) => {
                self.form = Some(Form::default());
                return self.on_form(add_account::Msg::Choose(choice));
            }
            Message::EditAccount(id) => {
                if let Some(account) = self.accounts.iter().find(|a| a.id == id) {
                    self.form = Some(Form::for_account(account));
                }
            }
            Message::AccountUpdated(result) => return self.on_account_updated(result),
            Message::CloseDrawer => {
                // Settings (a dialog) shows again once the account form
                // closes.
                self.form = None;
                self.drawer = None;
                self.core.set_show_context(false);
            }
            Message::Form(msg) => return self.on_form(msg),
            Message::StartLookup(generation) => return self.on_start_lookup(generation),
            Message::Discovered(generation, found) => {
                if let Some(form) = &mut self.form
                    && form.lookup_gen == generation
                {
                    form.apply(*found);
                }
            }
            Message::SubmitAccount => return self.on_submit_account(),
            Message::AccountAdded(result) => return self.on_account_added(result),
            Message::DismissNotice => self.notice = None,
            Message::Move(id, dest) => {
                let ids = self.thread_ids(id);
                let next = self.remove_and_advance(id);
                let undo = self.defer(ids, PendingKind::Move(dest), 1);
                return Task::batch([next, undo]);
            }
            Message::Delete(id) => {
                let ids = self.thread_ids(id);
                let next = self.remove_and_advance(id);
                let undo = self.defer(ids, PendingKind::Delete, 1);
                return Task::batch([next, undo]);
            }
            Message::Undo(generation) => {
                if self.pending.iter().any(|p| p.generation == generation) {
                    self.pending.retain(|p| p.generation != generation);
                    tracing::debug!("action undone");
                    self.reload_messages();
                }
            }
            Message::CommitPending(generation) => return self.on_commit_pending(generation),
            Message::ListClick(id) => return self.on_list_click(id),
            Message::ModifiersChanged(modifiers) => self.modifiers = modifiers,
            Message::ClearPicked => {
                self.picked.clear();
                self.selecting = false;
            }
            Message::ToggleSelecting => {
                self.selecting = !self.selecting;
                if !self.selecting {
                    self.picked.clear();
                }
            }
            Message::PickAll => self.picked = self.messages.iter().map(|m| m.id).collect(),
            Message::BulkMove(dest) => return self.on_bulk_move(dest),
            Message::BulkRead(unread) => return self.on_bulk_read(unread),
            Message::MarkAllRead => return self.on_mark_all_read(),
            Message::ShowMessageMenu(id) => self.message_menu = id,
            Message::PickFromMenu(message) => {
                self.message_menu = None;
                return cosmic::Application::update(self, *message);
            }
            Message::UnreadFromHere(id) => return self.on_unread_from_here(id),
            Message::ShowSource(id) => return self.on_show_source(id),
            Message::SourceLoaded(id, Ok(raw)) => {
                // Unless another conversation was opened meanwhile.
                if self.conversation.iter().any(|m| m.id == id) {
                    self.source = Some(Source::new(id, &raw));
                }
            }
            Message::SourceLoaded(_, Err(e)) => {
                return cosmic::Application::update(self, Message::Done(Err(e)));
            }
            Message::SourceAction(action) => {
                // Read-only: selection, movement and copy, never edits.
                if !action.is_edit()
                    && let Some(source) = &mut self.source
                {
                    source.editor.perform(action);
                }
            }
            Message::CopySource => {
                if let Some(source) = &self.source {
                    let toast = self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("text-copied")))
                        .map(cosmic::Action::App);
                    let text = source.text.clone();
                    return Task::batch([cosmic::iced::clipboard::write(text), toast]);
                }
            }
            Message::CloseSource => self.source = None,
            Message::ToggleMoveMenu => self.move_menu = !self.move_menu,
            Message::ShowAllMessages => self.show_all_messages = true,
            Message::CloseMoveMenu => self.move_menu = false,
            Message::MoveTo(id, folder) => {
                self.move_menu = false;
                return cosmic::Application::update(
                    self,
                    Message::Move(id, Destination::Folder(folder)),
                );
            }
            Message::SyncAccount(id) => {
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    let _ = service.sync_account(id).await;
                    Message::Done(Ok(()))
                });
            }
            Message::OpenLink(url) => return self.on_open_link(url),
            Message::AskRemoveAccount(id) => self.confirm_remove = Some(id),
            Message::AskDeleteFolder(id) => {
                self.folder_menu = None;
                self.confirm_delete_folder = Some(id);
            }
            Message::ToggleFolderMenu(section, id) => {
                let menu = Some((section, id));
                self.folder_menu = if self.folder_menu == menu { None } else { menu };
            }
            Message::CloseFolderMenu(section, id) => {
                self.folder_menu.take_if(|menu| *menu == (section, id));
            }
            Message::HoverFolder(section, id, true) => self.hovered_folder = Some((section, id)),
            // The next row may have said so first.
            Message::HoverFolder(section, id, false) => {
                self.hovered_folder.take_if(|row| *row == (section, id));
            }
            Message::PointAtRow(id) => self.row_menus.pointed = Some(id),
            Message::RowMenuOpen(id) => self.row_menus.open = id,
            Message::DragOverFolder(section, id, true) => self.drop_over = Some((section, id)),
            // The next row may have said so first.
            Message::DragOverFolder(section, id, false) => {
                self.drop_over.take_if(|row| *row == (section, id));
            }
            Message::DroppedOnFolder(folder, data) => {
                return self.on_dropped_on_folder(folder, &data);
            }
            Message::Favourite(msg) => self.on_favourite(msg),
            Message::SetFolderColor(id, color) => return self.on_set_folder_color(id, color),
            Message::SetFolderOffline(id, offline) => {
                return self.on_set_folder_offline(id, offline);
            }
            Message::DeleteFolder(id) => return self.on_delete_folder(id),
            Message::FolderDeleted(name, result) => return self.on_folder_deleted(name, result),
            Message::AskRenameFolder(id) => return self.on_ask_rename_folder(id),
            Message::FolderNameInput(name) => {
                if let Some(renaming) = &mut self.renaming {
                    renaming.1 = name;
                }
            }
            Message::RenameFolder => return self.on_rename_folder(),
            Message::FolderRenamed(name, result) => {
                self.reload();
                if let Err(e) = result {
                    tracing::warn!(folder = name, "could not rename folder: {e}");
                    self.notice = Some(fl!("folder-rename-failed", name = name, error = e));
                }
            }
            Message::CloseSettings => self.settings_open = false,
            Message::CloseAccountForm => self.form = None,
            Message::CancelDialog => {
                self.confirm_delete_folder = None;
                self.renaming = None;
                self.confirm_remove = None;
                self.confirm_unsubscribe = None;
            }
            Message::RemoveAccount(id) => return self.on_remove_account(id),
            Message::NotificationReply(account, folder, id) => {
                return self.on_notification_reply(account, folder, id);
            }
            Message::NotificationClicked(account, folder, message) => {
                return self.on_notification_clicked(account, folder, message);
            }
        }
        Task::none()
    }

    pub(super) fn active_mailbox(&self) -> Option<Mailbox> {
        Some(self.active)
    }
}
