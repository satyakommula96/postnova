// SPDX-License-Identifier: GPL-3.0-only

//! Writing and sending: the composer, drafts, the outbox, keys and signatures.

use super::*;

impl App {
    pub(super) fn on_discard(&mut self) -> Task<Message> {
        // A discarded message's saved draft goes too.
        let Some(composer) = self.composer.take() else {
            return Task::none();
        };
        if let (Some(_), Some(account), Ok(service)) = (
            composer.saved_at,
            composer.account_id(),
            self.service.clone(),
        ) {
            let id = composer.draft_id.clone();
            return cosmic::task::future(async move {
                Message::Done(
                    service
                        .delete_draft(account, &id)
                        .await
                        .map_err(|e| e.to_string()),
                )
            });
        }
        Task::none()
    }

    pub(super) fn on_import_key_data(
        &mut self,
        file: Option<Result<(String, Vec<u8>), String>>,
    ) -> Task<Message> {
        let Some(file) = file else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = match file {
                Ok((name, data)) => tokio::task::spawn_blocking(move || {
                    let scheme = mail_core::crypto::Scheme::for_key_file(&name, &data);
                    mail_core::crypto::Gpg::default()
                        .import(scheme, &data)
                        .map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string())),
                Err(e) => Err(e),
            };
            Message::KeyImported(result)
        })
    }

    pub(super) fn on_key_imported(
        &mut self,
        result: Result<mail_core::crypto::Imported, String>,
    ) -> Task<Message> {
        let text = match &result {
            Ok(imported) => {
                tracing::info!(new = imported.new, secret = imported.secret, "key imported");
                let addresses = if imported.addresses.is_empty() {
                    "?".to_owned()
                } else {
                    imported.addresses.join(", ")
                };
                if imported.new == 0 && imported.secret == 0 {
                    fl!("key-unchanged", addresses = addresses)
                } else {
                    fl!(
                        "key-imported",
                        secret = imported.secret.min(1),
                        addresses = addresses
                    )
                }
            }
            Err(e) => {
                tracing::warn!("key import failed: {e}");
                fl!("key-import-failed", error = e.clone())
            }
        };
        // The composer's key note may have changed.
        self.key_check_pending = None;
        if let Some(composer) = &mut self.composer {
            composer.key_note = None;
        }
        let recheck = self.check_keys();
        let toast = self
            .toasts
            .push(widget::toaster::Toast::new(text))
            .map(cosmic::Action::App);
        Task::batch([toast, recheck])
    }

    pub(super) fn on_draft_saved(
        &mut self,
        id: String,
        result: Result<(), String>,
        manual: bool,
    ) -> Task<Message> {
        // The composer may have been replaced or sent meanwhile.
        let Some(composer) = self
            .composer
            .as_mut()
            .into_iter()
            .chain(self.outbox.iter_mut().map(|o| &mut o.composer))
            .find(|c| c.draft_id == id)
        else {
            return Task::none();
        };
        composer.saving = false;
        match result {
            Ok(()) => {
                composer.saved_at = Some(chrono::Local::now());
                if manual {
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("draft-saved")))
                        .map(cosmic::Action::App);
                }
            }
            Err(e) => {
                tracing::warn!("saving draft failed: {e}");
                composer.dirty = true;
                if manual {
                    composer.error = Some(e);
                }
            }
        }
        Task::none()
    }

    pub(super) fn on_edit_draft(
        &mut self,
        summary: MessageSummary,
        result: Result<MessageBody, String>,
    ) -> Task<Message> {
        match result {
            Ok(body) => {
                let (text, quote) =
                    mail_core::compose::split_saved(&body.text, body.html.as_deref());
                let draft = mail_core::compose::Draft {
                    to: summary.to.clone(),
                    cc: summary.cc.clone(),
                    bcc: vec![],
                    subject: summary.subject.clone(),
                    body: text,
                    in_reply_to: None,
                    references: vec![],
                    quote,
                };
                let id = summary.message_id.clone().unwrap_or_default();
                self.composer = Some(Composer::from_saved(
                    &self.accounts,
                    summary.account_id,
                    draft,
                    id,
                    &summary.from.email,
                ));
            }
            Err(e) => self.notice = Some(e),
        }
        Task::none()
    }

    pub(super) fn on_send(&mut self) -> Task<Message> {
        let Some(composer) = &mut self.composer else {
            return Task::none();
        };
        if let Err(e) = composer.outgoing() {
            composer.error = Some(e);
            return Task::none();
        }
        if composer.asks_for_attachment(composer::SendTime::Now) {
            return Task::none();
        }
        // The composer closes now; the message waits out the undo
        // window before it reaches the server.
        let Some(mut composer) = self.composer.take() else {
            return Task::none();
        };
        composer.error = None;
        self.pending_gen += 1;
        let generation = self.pending_gen;
        self.outbox.push(Outgoing {
            generation,
            composer,
            sending: false,
        });
        let toast = widget::toaster::Toast::new(fl!("sending-soon"))
            .duration(widget::toaster::Duration::Custom(UNDO_WINDOW))
            .action(fl!("undo"), move |_| Message::UndoSend(generation));
        let toast = self.toasts.push(toast).map(cosmic::Action::App);
        let send = cosmic::task::future(async move {
            tokio::time::sleep(UNDO_WINDOW).await;
            Message::SendNow(generation)
        });
        Task::batch([toast, send])
    }

    /// Sends what was asked about, at the time first picked.
    pub(super) fn on_send_anyway(&mut self) -> Task<Message> {
        match self.composer.as_mut().and_then(Composer::send_anyway) {
            Some(composer::SendTime::Now) => self.on_send(),
            Some(composer::SendTime::At(at)) => self.on_send_at(at),
            None => Task::none(),
        }
    }

    pub(super) fn on_send_at(&mut self, at: chrono::DateTime<chrono::Local>) -> Task<Message> {
        let (Some(composer), Ok(service)) = (&mut self.composer, self.service.clone()) else {
            return Task::none();
        };
        let (account, out) = match composer.outgoing() {
            Ok(o) => o,
            Err(e) => {
                composer.error = Some(e);
                return Task::none();
            }
        };
        if composer.asks_for_attachment(composer::SendTime::At(at)) {
            return Task::none();
        }
        if let Err(e) = service.queue_message(account, &out, at.with_timezone(&chrono::Utc)) {
            composer.error = Some(e.to_string());
            return Task::none();
        }
        self.composer = None;
        self.reload_outbox();
        self.toasts
            .push(widget::toaster::Toast::new(fl!(
                "scheduled-for",
                when = at.format("%a %b %-d, %H:%M").to_string()
            )))
            .map(cosmic::Action::App)
    }

    pub(super) fn on_outbox_edit(&mut self, id: i64) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        match service.unqueue(id) {
            Ok(Some(item)) => {
                let save = self.save_replaced_composer();
                self.composer = Some(Composer::from_outgoing(
                    &self.accounts,
                    item.account,
                    item.message,
                ));
                self.drawer = None;
                self.core.set_show_context(false);
                self.reload_outbox();
                return save;
            }
            Ok(None) => self.reload_outbox(),
            Err(e) => self.notice = Some(e.to_string()),
        }
        Task::none()
    }

    pub(super) fn on_undo_send(&mut self, generation: u64) -> Task<Message> {
        let Some(index) = self
            .outbox
            .iter()
            .position(|o| o.generation == generation && !o.sending)
        else {
            return Task::none();
        };
        let outgoing = self.outbox.remove(index);
        tracing::debug!("sending undone");
        // A message started meanwhile is kept as a draft.
        let save = self.save_replaced_composer();
        self.composer = Some(outgoing.composer);
        let toast = self
            .toasts
            .push(widget::toaster::Toast::new(fl!("send-undone")))
            .map(cosmic::Action::App);
        Task::batch([save, toast, self.show_window()])
    }

    pub(super) fn on_composer(&mut self, msg: composer::Msg) -> Task<Message> {
        let address_edit = matches!(
            msg,
            composer::Msg::To(_) | composer::Msg::Cc(_) | composer::Msg::Bcc(_)
        );
        let mut tasks = Vec::new();
        if let Some(composer) = &mut self.composer {
            let keys_before = key_check(&self.accounts, composer);
            composer.update(msg);
            if let Some((checker, word)) = composer.corrections_wanted() {
                tasks.push(spelling::suggest(checker, word));
            }
            // Signing or encrypting: look the keys up again when what
            // they depend on changed (or no answer is shown yet).
            let keys = key_check(&self.accounts, composer);
            if keys != keys_before {
                composer.key_note = None;
            }
            if address_edit {
                // Suggest people as an address is typed.
                composer.suggestions = match (composer.address_query(), &self.service) {
                    (Some(query), Ok(service)) => {
                        let chosen = composer.chosen_addresses();
                        service
                            .contacts(&query, 8)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|a| !chosen.contains(&a.email.to_lowercase()))
                            .take(6)
                            .collect()
                    }
                    _ => Vec::new(),
                };
            }
            if composer.dirty {
                // Save once typing pauses.
                self.compose_gen += 1;
                let generation = self.compose_gen;
                tasks.push(cosmic::task::future(async move {
                    tokio::time::sleep(AUTOSAVE_AFTER).await;
                    Message::AutoSave(generation)
                }));
            }
        }
        tasks.push(self.check_keys());
        Task::batch(tasks)
    }

    pub(super) fn on_sent(
        &mut self,
        generation: u64,
        result: Result<(AccountId, bool), String>,
    ) -> Task<Message> {
        let Some(index) = self.outbox.iter().position(|o| o.generation == generation) else {
            return Task::none();
        };
        let outgoing = self.outbox.remove(index);
        let quit = self.quit_when_sent && self.outbox.is_empty();
        match result {
            Ok((account, queued)) => {
                tracing::info!(account, queued, "message sent or queued");
                if quit {
                    exit_now();
                }
                let text = if queued {
                    fl!("sent-when-online")
                } else {
                    fl!("message-sent")
                };
                let toast = self
                    .toasts
                    .push(widget::toaster::Toast::new(text))
                    .map(cosmic::Action::App);
                // Picks up the copy in Sent so the conversation shows it.
                Task::batch([
                    toast,
                    cosmic::Application::update(self, Message::SyncAccount(account)),
                ])
            }
            Err(e) => {
                tracing::warn!("sending failed: {e}");
                // Back to the composer, with the error, to retry.
                self.quit_when_sent = false;
                let mut composer = outgoing.composer;
                composer.sending = false;
                composer.error = Some(e);
                let save = self.save_replaced_composer();
                self.composer = Some(composer);
                Task::batch([save, self.show_window()])
            }
        }
    }

    pub(super) fn on_save_signature(&mut self) -> Task<Message> {
        let (Some(account), Ok(service)) =
            (self.accounts.get(self.signature_account), &self.service)
        else {
            return Task::none();
        };
        let result = service.set_signature(account.id, &self.signature_editor.text());
        if result.is_ok() {
            self.reload();
            return self
                .toasts
                .push(widget::toaster::Toast::new(fl!("signature-saved")))
                .map(cosmic::Action::App);
        }
        Task::done(cosmic::Action::App(Message::Done(
            result.map_err(|e| e.to_string()),
        )))
    }

    /// Saves the other addresses typed for an account in the settings.
    pub(super) fn on_save_aliases(&mut self, account: AccountId) -> Task<Message> {
        let (Some(text), Ok(service)) = (self.alias_edits.get(&account), &self.service) else {
            return Task::none();
        };
        let text = match mail_core::compose::parse_addresses(text) {
            Ok(aliases) => match service.set_aliases(account, &aliases) {
                Ok(()) => {
                    self.alias_edits.remove(&account);
                    self.reload();
                    fl!("aliases-saved")
                }
                Err(e) => e.to_string(),
            },
            // Kept in the field, to put right.
            Err(bad) => fl!("error-address", field = fl!("aliases"), value = bad),
        };
        self.toasts
            .push(widget::toaster::Toast::new(text))
            .map(cosmic::Action::App)
    }

    pub(super) fn on_quick_reply_send(&mut self) -> Task<Message> {
        let text = self.quick_reply.trim().to_owned();
        let Some(latest) = self.conversation.last().map(|m| m.id) else {
            return Task::none();
        };
        if text.is_empty() {
            return Task::none();
        }
        // A reply to everyone, with the signature and quote, sent
        // the usual way (undo window, outbox when offline).
        let save = self.save_replaced_composer();
        self.open_composer(ComposeKind::Reply(latest, ReplyKind::All), false);
        let Some(composer) = &mut self.composer else {
            return save;
        };
        composer.begin_with(&text);
        self.quick_reply.clear();
        let send = cosmic::Application::update(self, Message::Composer(composer::Msg::Send));
        Task::batch([save, send])
    }
}

/// Asks for files with the desktop's file picker and reads them.
pub(super) async fn pick_files() -> Result<Vec<mail_core::models::OutgoingAttachment>, String> {
    use cosmic::dialog::file_chooser::{self, open::Dialog};
    let response = match Dialog::new().title(fl!("attach-files")).open_files().await {
        Ok(response) => response,
        Err(file_chooser::Error::Cancelled) => return Ok(vec![]),
        Err(e) => return Err(fl!("file-picker-failed", error = e.to_string())),
    };
    let paths = response
        .urls()
        .iter()
        .filter_map(|url| url.to_file_path().ok())
        .collect();
    read_files(paths).await
}

/// The local files in a dropped `text/uri-list` (one URI a line, `#`
/// lines are comments). Anything but a `file:` URI is left out.
pub(super) fn dropped_paths(list: &str) -> Vec<std::path::PathBuf> {
    list.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|uri| {
            let rest = uri.strip_prefix("file://")?;
            // `file:///path` or `file://localhost/path`.
            let path = rest.strip_prefix("localhost").unwrap_or(rest);
            path.starts_with('/')
                .then(|| std::path::PathBuf::from(percent_decode(path)))
        })
        .collect()
}

/// Reads files to attach; one that cannot be read (or is a folder) is
/// reported by name.
pub(super) async fn read_files(
    paths: Vec<std::path::PathBuf>,
) -> Result<Vec<mail_core::models::OutgoingAttachment>, String> {
    let mut files = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "attachment".into());
        let data = tokio::fs::read(&path).await.map_err(|e| {
            fl!(
                "file-read-failed",
                name = name.clone(),
                error = e.to_string()
            )
        })?;
        files.push(mail_core::models::OutgoingAttachment {
            mime_type: mail_core::models::guess_mime(&name).to_owned(),
            name,
            data: std::sync::Arc::new(data),
        });
    }
    Ok(files)
}

impl App {
    /// Looks the composer's keys up in the background when signing or
    /// encrypting is chosen and no answer is shown or on its way.
    pub(super) fn check_keys(&mut self) -> Task<Message> {
        let Some(composer) = &self.composer else {
            return Task::none();
        };
        let Some(check) = key_check(&self.accounts, composer) else {
            return Task::none();
        };
        if composer.key_note.is_some() || self.key_check_pending.as_ref() == Some(&check) {
            return Task::none();
        }
        self.key_check_pending = Some(check.clone());
        let service = self.service.clone().ok();
        cosmic::task::future(async move {
            let note = tokio::task::spawn_blocking({
                let check = check.clone();
                move || check.run(service.as_ref())
            })
            .await
            .unwrap_or_else(|e| (true, e.to_string()));
            Message::KeysChecked(check, note)
        })
    }
}

/// Asks for a key file; `None` when cancelled.
pub(super) async fn pick_key_file() -> Option<Result<(String, Vec<u8>), String>> {
    use cosmic::dialog::file_chooser::{self, open::Dialog};
    let response = match Dialog::new()
        .title(fl!("import-key-title"))
        .open_file()
        .await
    {
        Ok(response) => response,
        Err(file_chooser::Error::Cancelled) => return None,
        Err(e) => return Some(Err(fl!("file-picker-failed", error = e.to_string()))),
    };
    let path = response.url().to_file_path().ok()?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(
        tokio::fs::read(&path)
            .await
            .map(|data| (name.clone(), data))
            .map_err(|e| fl!("file-read-failed", name = name, error = e.to_string())),
    )
}

/// The keyring lookup the composer's signing/encryption choice needs.
pub(super) fn key_check(
    accounts: &[Account],
    composer: &composer::Composer,
) -> Option<composer::KeyCheck> {
    let id = composer.account_id()?;
    let account = accounts.iter().find(|a| a.id == id)?;
    composer.key_check(composer.alias().unwrap_or(&account.config.email))
}

#[cfg(test)]
mod dropped {
    use super::dropped_paths;
    use std::path::PathBuf;

    #[test]
    fn dropped_uri_lists_become_paths() {
        let list = "# from the file manager\r\nfile:///home/me/Report%20Q3.pdf\r\nfile://localhost/tmp/a.txt\r\nhttps://example.org/x.png\r\nfile://otherhost/share/b\r\n";
        assert_eq!(
            dropped_paths(list),
            [
                PathBuf::from("/home/me/Report Q3.pdf"),
                PathBuf::from("/tmp/a.txt")
            ]
        );
    }
}
