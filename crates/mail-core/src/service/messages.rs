// SPDX-License-Identifier: GPL-3.0-only

//! Message bodies, flags, moving and deleting, unsubscribing.

use super::*;

impl MailService {
    /// The message body, from the cache or downloaded.
    pub async fn body(&self, id: MessageId) -> Result<MessageBody> {
        if let Some(body) = self.cached_body(id)? {
            return Ok(body);
        }
        let (account, folder, uid) = self.locate(id)?;
        let path = &folder.path;
        let raw = self
            .on_server(&account, |mut session| async move {
                let result = session.fetch_raw(path, uid).await;
                (session, result)
            })
            .await?;
        self.store_body(id, &raw)
    }

    /// Bodies for several messages: cached ones at once, the rest in one
    /// request per folder. Very large messages are skipped (open them to
    /// load them); failures just leave a message out.
    pub async fn load_bodies(&self, ids: &[MessageId]) -> Vec<MessageBody> {
        let mut out = Vec::new();
        let mut missing: Vec<MessageId> = Vec::new();
        for id in ids {
            match self.cached_body(*id) {
                Ok(Some(body)) => out.push(body),
                _ => missing.push(*id),
            }
        }
        let Ok(groups) = self.group(&missing) else {
            return out;
        };
        for ((account, folder), uids) in groups {
            let Ok((account, folder)) = self.account_folder(account, folder) else {
                continue;
            };
            let Ok(mut session) = self.session(&account).await else {
                continue;
            };
            let result = session.fetch_raw_many(&folder.path, &uids).await;
            self.release(account.id, session, &result);
            let Ok(raws) = result else { continue };
            let by_uid: HashMap<u32, MessageId> = {
                let db = locked(&self.db);
                missing
                    .iter()
                    .filter_map(|id| db.message(*id).ok())
                    .filter(|m| m.folder_id == folder.id)
                    .map(|m| (m.uid, m.id))
                    .collect()
            };
            for (uid, raw) in raws {
                if let Some(id) = by_uid.get(&uid)
                    && let Ok(body) = self.store_body(*id, &raw)
                {
                    out.push(body);
                }
            }
        }
        out
    }

    pub async fn set_unread(&self, id: MessageId, unread: bool) -> Result<()> {
        self.set_flag(id, Flag::Seen, !unread, |db| db.set_unread(id, unread))
            .await
    }

    /// Marks many messages read or unread: one cache update, then one
    /// `UID STORE` per folder.
    pub async fn set_unread_many(&self, ids: &[MessageId], unread: bool) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let groups = self.group(ids)?;
        {
            let db = locked(&self.db);
            for id in ids {
                db.set_unread(*id, unread)?;
            }
        }
        for (account, _) in groups.keys() {
            self.emit(Event::MailboxChanged(*account));
        }
        tracing::info!(count = ids.len(), unread, "marking messages");
        let mut result = Ok(());
        for ((account, folder), uids) in groups {
            let (account, folder) = self.account_folder(account, folder)?;
            let (path, uids) = (&folder.path, &uids);
            let stored = self
                .on_server(&account, |mut session| async move {
                    let result = session.set_flag(path, uids, Flag::Seen, !unread).await;
                    (session, result)
                })
                .await;
            let change = PendingChange::Flag {
                flag: PendingFlag::Seen,
                on: !unread,
            };
            if let Err(e) = self.queue_if_offline(stored, folder.id, uids, change) {
                tracing::warn!(folder = folder.path, "could not store flags: {e}");
                result = Err(e);
            }
        }
        result
    }

    pub async fn set_flagged(&self, id: MessageId, flagged: bool) -> Result<()> {
        self.set_flag(id, Flag::Flagged, flagged, |db| db.set_flagged(id, flagged))
            .await
    }

    /// Flags the message a reply was sent to as `\Answered`, best effort.
    pub(super) async fn mark_answered(&self, account: AccountId, message_id: &str) {
        let ids = match locked(&self.db).ids_by_message_id(account, message_id) {
            Ok(ids) => ids,
            Err(e) => {
                tracing::warn!("could not find the replied message: {e}");
                return;
            }
        };
        for id in ids {
            let result = self
                .set_flag(id, Flag::Answered, true, |db| db.set_answered(id, true))
                .await;
            if let Err(e) = result {
                tracing::warn!("could not mark the message replied: {e}");
            }
        }
    }

    /// Updates the cache first so the UI responds at once, then the server.
    pub(super) async fn set_flag(
        &self,
        id: MessageId,
        flag: Flag,
        on: bool,
        local: impl FnOnce(&Db) -> Result<()>,
    ) -> Result<()> {
        local(&locked(&self.db))?;
        let (account, folder, uid) = self.locate(id)?;
        self.emit(Event::MailboxChanged(account.id));
        let path = &folder.path;
        let result = self
            .on_server(&account, |mut session| async move {
                let result = session.set_flag(path, &[uid], flag, on).await;
                (session, result)
            })
            .await;
        let change = PendingChange::Flag {
            flag: flag.into(),
            on,
        };
        self.queue_if_offline(result, folder.id, &[uid], change)
            .map(|_| ())
    }

    /// Deletes a folder (a label, on Gmail) on the server and forgets it.
    /// Inbox, Sent, Drafts, Trash, Junk and Archive cannot be deleted.
    pub async fn delete_folder(&self, folder: FolderId) -> Result<()> {
        let folder = locked(&self.db).folder(folder)?;
        if folder.role.is_some() {
            return Err(Error::Folder(format!(
                "{} is a system folder and cannot be deleted",
                folder.name
            )));
        }
        let account = locked(&self.db).account(folder.account_id)?;
        // Gmail removes a label from every message before answering, which
        // can take minutes: a session of its own, with a long silence limit.
        let credential = self.credential(&account).await?;
        let deleted = async {
            let mut session =
                Connection::connect_with(&account.config, &credential, Some(SLOW_FOLDER_TIMEOUT))
                    .await?;
            session.delete_folder(&folder.path).await?;
            session.logout().await;
            Ok::<_, Error>(())
        }
        .await;
        // Whatever the answer (or none), the folder list says what happened:
        // a timed-out delete may have gone through, and a folder that is
        // already gone needs no deleting.
        let mut session = self.session(&account).await?;
        let listed = session.list_folders().await;
        self.release(account.id, session, &listed);
        let remote = listed?;
        let gone = !remote.iter().any(|(path, _, _)| *path == folder.path);
        locked(&self.db).replace_folders(account.id, &remote)?;
        match deleted {
            Err(e) if !gone => return Err(e),
            Err(e) => tracing::info!(path = folder.path, "folder is gone despite: {e}"),
            Ok(()) => {}
        }
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Creates a folder (a label, on Gmail) on the server and here.
    pub async fn create_folder(&self, account: AccountId, name: &str) -> Result<FolderId> {
        let account = locked(&self.db).account(account)?;
        let mut session = self.session(&account).await?;
        let result = async {
            let path = session.new_folder(name).await?;
            Ok((path, session.list_folders().await?))
        }
        .await;
        self.release(account.id, session, &result);
        let (path, remote) = result?;
        locked(&self.db).replace_folders(account.id, &remote)?;
        self.emit(Event::MailboxChanged(account.id));
        self.folders(account.id)?
            .into_iter()
            .find(|f| f.path == path)
            .map(|f| f.id)
            .ok_or(Error::NotFound("new folder"))
    }

    /// Renames a folder (a label, on Gmail) on the server and here; the
    /// folders inside it move along. Inbox, Sent, Drafts, Trash, Junk and
    /// Archive keep their names.
    pub async fn rename_folder(&self, folder: FolderId, name: &str) -> Result<()> {
        let folder = locked(&self.db).folder(folder)?;
        if folder.role.is_some() {
            return Err(Error::Folder(format!(
                "{} is a system folder and cannot be renamed",
                folder.name
            )));
        }
        let account = locked(&self.db).account(folder.account_id)?;
        // Like deleting, this can take Gmail minutes for a large label.
        let credential = self.credential(&account).await?;
        let mut session =
            Connection::connect_with(&account.config, &credential, Some(SLOW_FOLDER_TIMEOUT))
                .await?;
        let (path, separator) = session.rename_folder(&folder.path, name).await?;
        // Before the folders are listed again: one whose path is gone is
        // forgotten with its mail.
        locked(&self.db).rename_folder(account.id, &folder.path, &path, separator.as_deref())?;
        self.emit(Event::MailboxChanged(account.id));
        session.logout().await;
        // The server's filter knows the folder by its name.
        if self.rules()?.iter().any(|r| r.account_id == account.id) {
            let service = self.clone();
            tokio::spawn(async move { service.sync_filters().await });
        }
        Ok(())
    }

    /// Moves messages; they may come from different folders and accounts.
    /// Offline, the messages leave their folder at once and the move is
    /// made on the server at the next sync.
    pub async fn move_messages(&self, ids: &[MessageId], dest: Destination) -> Result<()> {
        self.keep_in_inbox(ids, dest)?;
        for ((account, folder), uids) in self.group(ids)? {
            let (account, folder) = self.account_folder(account, folder)?;
            let (account, folder, uids) = (&account, &folder, &uids);
            let result = self
                .on_server(account, |mut session| async move {
                    let result = self
                        .move_group(&mut session, account, folder, uids, dest)
                        .await;
                    (session, result)
                })
                .await;
            self.queue_if_offline(result, folder.id, uids, PendingChange::Move(dest.into()))?;
            self.forget(folder, uids)?;
            self.emit(Event::MailboxChanged(account.id));
        }
        Ok(())
    }

    /// Moves messages and looks into the folder they went to, so they are
    /// listed there at once and not only after the next regular sync.
    pub async fn move_and_show(&self, ids: &[MessageId], dest: Destination) -> Result<()> {
        // Before the move: it forgets the messages.
        let accounts: HashSet<AccountId> = self
            .group(ids)?
            .into_iter()
            .map(|((account, _), _)| account)
            .collect();
        self.move_messages(ids, dest).await?;
        for account in accounts {
            let target = self.target_folder(account, dest)?;
            // The move is done; a failed look is made up for by the next sync.
            if let Some(target) = target
                && let Err(e) = self.sync_only(account, &target).await
            {
                tracing::info!(account, "could not look into the folder moved to: {e}");
            }
        }
        Ok(())
    }

    /// Moves messages to Trash, or deletes them for good if they are
    /// already there or the account has no Trash.
    pub async fn delete_messages(&self, ids: &[MessageId]) -> Result<()> {
        for ((account, folder), uids) in self.group(ids)? {
            let (account, folder) = self.account_folder(account, folder)?;
            let (account, folder, uids) = (&account, &folder, &uids);
            let result = self
                .on_server(account, |mut session| async move {
                    let result = self.delete_group(&mut session, account, folder, uids).await;
                    (session, result)
                })
                .await;
            self.queue_if_offline(result, folder.id, uids, PendingChange::Delete)?;
            self.forget(folder, uids)?;
            self.emit(Event::MailboxChanged(account.id));
        }
        Ok(())
    }

    pub(super) async fn delete_group(
        &self,
        session: &mut Connection,
        account: &Account,
        folder: &Folder,
        uids: &[u32],
    ) -> Result<()> {
        let trash = locked(&self.db).folder_by_role(account.id, FolderRole::Trash)?;
        match trash {
            Some(trash) if trash.id != folder.id => {
                session.move_messages(&folder.path, uids, &trash.path).await
            }
            _ => session.delete_messages(&folder.path, uids).await,
        }
    }

    fn account_folder(&self, account: AccountId, folder: FolderId) -> Result<(Account, Folder)> {
        let db = locked(&self.db);
        Ok((db.account(account)?, db.folder(folder)?))
    }

    /// The folder of this account that `dest` means, if it has one.
    fn target_folder(&self, account: AccountId, dest: Destination) -> Result<Option<Folder>> {
        let role = match dest {
            Destination::Folder(id) => return Ok(Some(locked(&self.db).folder(id)?)),
            Destination::Inbox => FolderRole::Inbox,
            Destination::Archive => FolderRole::Archive,
            Destination::Junk => FolderRole::Junk,
            Destination::Trash => FolderRole::Trash,
        };
        locked(&self.db).folder_by_role(account, role)
    }

    pub(super) async fn move_group(
        &self,
        session: &mut Connection,
        account: &Account,
        folder: &Folder,
        uids: &[u32],
        dest: Destination,
    ) -> Result<()> {
        let target = match self.target_folder(account.id, dest)? {
            Some(t) if t.account_id != account.id => {
                return Err(Error::NotFound("folder in this account"));
            }
            Some(t) => t.path,
            // Gmail archives by removing the Inbox label; the message stays in All Mail.
            None if dest == Destination::Archive && is_gmail(account) => {
                return session.delete_messages(&folder.path, uids).await;
            }
            // Archive and Junk are made when the server has neither.
            None if matches!(dest, Destination::Archive | Destination::Junk) => {
                let name = if dest == Destination::Archive {
                    "Archive"
                } else {
                    "Junk"
                };
                session.create_folder(name).await?;
                let remote = session.list_folders().await?;
                locked(&self.db).replace_folders(account.id, &remote)?;
                name.to_owned()
            }
            None => return Err(Error::NotFound("destination folder")),
        };
        if target == folder.path {
            return Ok(());
        }
        session.move_messages(&folder.path, uids, &target).await
    }

    /// Groups message ids by (account, folder) with their UIDs.
    pub(super) fn group(
        &self,
        ids: &[MessageId],
    ) -> Result<BTreeMap<(AccountId, FolderId), Vec<u32>>> {
        let db = locked(&self.db);
        let mut groups: BTreeMap<_, Vec<u32>> = BTreeMap::new();
        for id in ids {
            let m = db.message(*id)?;
            groups
                .entry((m.account_id, m.folder_id))
                .or_default()
                .push(m.uid);
        }
        Ok(groups)
    }

    /// Drops moved or deleted messages from the cache.
    fn forget(&self, folder: &Folder, uids: &[u32]) -> Result<()> {
        let mut db = locked(&self.db);
        let ids: Vec<MessageId> = db
            .messages(folder.id, i32::MAX as usize)?
            .into_iter()
            .filter(|m| uids.contains(&m.uid))
            .map(|m| m.id)
            .collect();
        db.delete_messages(&ids)
    }

    pub(super) fn locate(&self, id: MessageId) -> Result<(Account, Folder, u32)> {
        let db = locked(&self.db);
        let message = db.message(id)?;
        let folder = db.folder(message.folder_id)?;
        let account = db.account(folder.account_id)?;
        Ok((account, folder, message.uid))
    }

    /// Unsubscribes using the message's List-Unsubscribe method. Web-only
    /// links are returned for the caller to open in a browser.
    pub async fn unsubscribe(&self, id: MessageId) -> Result<Option<String>> {
        let body = self
            .cached_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        match body
            .unsubscribe
            .ok_or(Error::NotFound("unsubscribe link"))?
        {
            crate::models::Unsubscribe::OneClick(url) => {
                let http = crate::http::client()
                    .ok_or_else(|| Error::Tls("could not set up HTTPS".into()))?;
                let response = http
                    .post(&url)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body("List-Unsubscribe=One-Click")
                    .send()
                    .await
                    .map_err(|e| Error::Message(format!("unsubscribe request failed: {e}")))?;
                if !response.status().is_success() {
                    return Err(Error::Message(format!(
                        "unsubscribe was refused ({})",
                        response.status()
                    )));
                }
                tracing::info!("unsubscribed with one click");
                Ok(None)
            }
            crate::models::Unsubscribe::Mail(to) => {
                let account = locked(&self.db).message(id)?.account_id;
                let out = Outgoing {
                    to: vec![Address {
                        name: None,
                        email: to,
                    }],
                    subject: "unsubscribe".into(),
                    text: "unsubscribe".into(),
                    ..Default::default()
                };
                self.send(account, out).await?;
                tracing::info!("unsubscribed by email");
                Ok(None)
            }
            crate::models::Unsubscribe::Web(url) => Ok(Some(url)),
        }
    }
}
