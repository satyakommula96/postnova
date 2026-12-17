// SPDX-License-Identifier: GPL-3.0-only

//! Adding, editing and removing accounts and folders.

use super::*;

/// The field for a folder's new name.
pub(super) fn rename_id() -> widget::Id {
    widget::Id::new("rename-folder")
}

impl App {
    pub(super) fn on_account_updated(&mut self, result: Result<Account, String>) -> Task<Message> {
        match result {
            Ok(account) => {
                tracing::info!(account = account.id, "account settings saved");
                self.form = None;
                // Signed in again, or its settings put right: an error from
                // before (a refused sign-in, mostly) no longer holds.
                self.notice = None;
                self.sync_errors.remove(&account.id);
                self.reload();
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!("account-saved")))
                    .map(cosmic::Action::App);
            }
            Err(e) => {
                tracing::warn!("saving account failed: {e}");
                if let Some(form) = &mut self.form {
                    form.busy = false;
                    form.error = Some(e);
                }
            }
        }
        Task::none()
    }

    pub(super) fn on_form(&mut self, msg: add_account::Msg) -> Task<Message> {
        let Some(form) = &mut self.form else {
            return Task::none();
        };
        if let add_account::Msg::OpenLink(url) = msg {
            return self.on_open_link(url.to_owned());
        }
        if let add_account::Msg::SignInAgain = msg
            && let Some(id) = form.editing
        {
            let Ok(service) = self.service.clone() else {
                return Task::none();
            };
            form.busy = true;
            form.error = None;
            let form = form.clone();
            return cosmic::task::future(async move {
                let open = |url: &str| {
                    if let Err(e) = open::that_detached(url) {
                        tracing::warn!("could not open the browser: {e}");
                    }
                };
                Message::AccountUpdated(
                    service
                        .sign_in_again(id, open)
                        .await
                        .map_err(|e| form.describe_error(&e)),
                )
            });
        }
        if let add_account::Msg::Choose(choice) = msg
            && let Some(builtin) = choice.browser()
        {
            let Ok(service) = self.service.clone() else {
                return Task::none();
            };
            form.update(msg);
            form.busy = true;
            return cosmic::task::future(async move {
                let open = |url: &str| {
                    if let Err(e) = open::that_detached(url) {
                        tracing::warn!("could not open the browser: {e}");
                    }
                };
                Message::AccountAdded(
                    service
                        .add_provider_account(builtin, open)
                        .await
                        .map_err(|e| e.to_string()),
                )
            });
        }
        let email_changed = matches!(msg, add_account::Msg::Email(_));
        form.update(msg);
        if email_changed && form.wants_lookup() {
            let generation = form.lookup_gen;
            return cosmic::task::future(async move {
                tokio::time::sleep(LOOKUP_DEBOUNCE).await;
                Message::StartLookup(generation)
            });
        }
        Task::none()
    }

    pub(super) fn on_start_lookup(&mut self, generation: u64) -> Task<Message> {
        let Some(form) = &mut self.form else {
            return Task::none();
        };
        if form.lookup_gen != generation || !form.wants_lookup() {
            return Task::none();
        }
        form.lookup = add_account::Lookup::Searching;
        let (name, email) = (form.name.clone(), form.email.trim().to_owned());
        cosmic::task::future(async move {
            Message::Discovered(
                generation,
                Box::new(mail_core::autoconfig::discover(&name, &email).await),
            )
        })
    }

    pub(super) fn on_submit_account(&mut self) -> Task<Message> {
        let (Some(form), Ok(service)) = (&mut self.form, self.service.clone()) else {
            return Task::none();
        };
        match form.config() {
            Err(e) => form.error = Some(e),
            Ok(config) if form.editing.is_some() => {
                form.busy = true;
                let (id, password, color) = (
                    form.editing.unwrap_or_default(),
                    form.new_password(),
                    form.color,
                );
                return cosmic::task::future(async move {
                    Message::AccountUpdated(
                        service
                            .update_account(id, config, password, color)
                            .await
                            .map_err(|e| e.to_string()),
                    )
                });
            }
            Ok(config) if config.auth.is_oauth() => {
                form.busy = true;
                let form = form.clone();
                return cosmic::task::future(async move {
                    let open = |url: &str| {
                        if let Err(e) = open::that_detached(url) {
                            tracing::warn!("could not open the browser: {e}");
                        }
                    };
                    Message::AccountAdded(
                        service
                            .add_oauth_account(config, open)
                            .await
                            .map_err(|e| form.describe_error(&e)),
                    )
                });
            }
            Ok(config) => {
                form.busy = true;
                let password = form.password.clone();
                let form = form.clone();
                return cosmic::task::future(async move {
                    Message::AccountAdded(
                        service
                            .add_account(config, password)
                            .await
                            .map_err(|e| form.describe_error(&e)),
                    )
                });
            }
        }
        Task::none()
    }

    pub(super) fn on_account_added(&mut self, result: Result<Account, String>) -> Task<Message> {
        match result {
            Ok(account) => {
                self.form = None;
                self.reload();
                let Ok(service) = self.service.clone() else {
                    return Task::none();
                };
                return cosmic::task::future(async move {
                    Message::Done(
                        service
                            .sync_account(account.id)
                            .await
                            .map(|_| ())
                            .map_err(|e| e.to_string()),
                    )
                });
            }
            Err(e) => {
                tracing::warn!("adding account failed: {e}");
                if let Some(form) = &mut self.form {
                    form.busy = false;
                    // A failed browser sign-in goes back to the buttons;
                    // an app-password form stays to be corrected.
                    if form.choice.and_then(add_account::Choice::browser).is_some() {
                        form.choice = None;
                    }
                    form.error = Some(e);
                }
            }
        }
        Task::none()
    }

    pub(super) fn on_delete_folder(&mut self, id: mail_core::models::FolderId) -> Task<Message> {
        self.confirm_delete_folder = None;
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let Some(folder) = self.folders.values().flatten().find(|f| f.id == id) else {
            return Task::none();
        };
        let name = sidebar::folder_label(folder);
        let account = folder.account_id;
        // Leave the folder before it goes away.
        if self.active == Mailbox::Folder(id) {
            let inbox = self.folders.get(&account).and_then(|folders| {
                folders
                    .iter()
                    .find(|f| f.role == Some(FolderRole::Inbox))
                    .map(|f| f.id)
            });
            self.active = inbox.map_or(Mailbox::Combined(FolderRole::Inbox), Mailbox::Folder);
            self.selected = None;
            self.clear_reader();
            self.reload_messages();
        }
        let toast = self
            .toasts
            .push(widget::toaster::Toast::new(fl!(
                "folder-deleting",
                name = name.as_str()
            )))
            .map(cosmic::Action::App);
        let delete = cosmic::task::future(async move {
            let result = service.delete_folder(id).await.map_err(|e| e.to_string());
            Message::FolderDeleted(name, result)
        });
        Task::batch([toast, delete])
    }

    pub(super) fn on_folder_deleted(
        &mut self,
        name: String,
        result: Result<(), String>,
    ) -> Task<Message> {
        match result {
            Ok(()) => {
                self.reload();
                return self
                    .toasts
                    .push(widget::toaster::Toast::new(fl!(
                        "folder-deleted",
                        name = name
                    )))
                    .map(cosmic::Action::App);
            }
            Err(e) => {
                tracing::warn!(folder = name, "could not delete folder: {e}");
                self.notice = Some(fl!("folder-delete-failed", name = name, error = e));
            }
        }
        Task::none()
    }

    pub(super) fn on_ask_rename_folder(&mut self, id: FolderId) -> Task<Message> {
        self.folder_menu = None;
        let Some(folder) = self.folders.values().flatten().find(|f| f.id == id) else {
            return Task::none();
        };
        self.renaming = Some((id, folder.name.clone()));
        Task::batch([
            widget::text_input::focus(rename_id()),
            widget::text_input::select_all(rename_id()),
        ])
    }

    /// The folder being renamed, its name and the new one, once there is
    /// one.
    pub(super) fn new_folder_name(&self) -> Option<(FolderId, &str, &str)> {
        let (id, new) = self.renaming.as_ref()?;
        let folder = self.folders.values().flatten().find(|f| f.id == *id)?;
        let new = new.trim();
        (!new.is_empty() && new != folder.name).then_some((*id, &folder.name, new))
    }

    pub(super) fn on_rename_folder(&mut self) -> Task<Message> {
        let Some((id, old, new)) = self.new_folder_name() else {
            return Task::none();
        };
        let (old, new) = (old.to_owned(), new.to_owned());
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        self.renaming = None;
        cosmic::task::future(async move {
            let result = service.rename_folder(id, &new).await;
            Message::FolderRenamed(old, result.map_err(|e| e.to_string()))
        })
    }

    pub(super) fn on_set_folder_color(
        &mut self,
        id: mail_core::models::FolderId,
        color: Option<[u8; 3]>,
    ) -> Task<Message> {
        self.folder_menu = None;
        let Ok(service) = &self.service else {
            return Task::none();
        };
        if let Err(e) = service.set_folder_color(id, color) {
            tracing::warn!(folder = id, "could not set folder colour: {e}");
            self.notice = Some(e.to_string());
        }
        self.reload();
        Task::none()
    }

    /// A folder's offline choice changed: kept, and the account synced so
    /// more mail (or bodies) comes down now.
    pub(super) fn on_set_folder_offline(
        &mut self,
        id: mail_core::models::FolderId,
        offline: mail_core::models::Offline,
    ) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        if let Err(e) = service.set_folder_offline(id, offline) {
            tracing::warn!(folder = id, "could not set what is kept offline: {e}");
            self.notice = Some(e.to_string());
            return Task::none();
        }
        self.reload();
        let account = self
            .folders
            .iter()
            .find(|(_, folders)| folders.iter().any(|f| f.id == id))
            .map(|(account, _)| *account);
        match account {
            Some(account) => cosmic::task::future(async move {
                let _ = service.sync_account(account).await;
                Message::Done(Ok(()))
            }),
            None => Task::none(),
        }
    }

    pub(super) fn on_remove_account(&mut self, id: AccountId) -> Task<Message> {
        self.confirm_remove = None;
        if let Ok(service) = &self.service {
            if let Err(e) = service.remove_account(id) {
                tracing::warn!(account = id, "could not remove account: {e}");
                self.notice = Some(e.to_string());
            } else {
                tracing::info!(account = id, "account removed");
                // Gone, so no longer offline either.
                self.came_online(id);
                lifecycle::sync_recovered(&mut self.notice, &mut self.sync_errors, id);
            }
        }
        self.selected = None;
        self.clear_reader();
        self.reload();
        Task::none()
    }
}
