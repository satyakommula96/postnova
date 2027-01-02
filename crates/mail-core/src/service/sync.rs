// SPDX-License-Identifier: GPL-3.0-only

//! Syncing folders with the server, over a pool of IMAP sessions.

use super::*;

impl MailService {
    pub async fn sync_all(&self) -> Result<()> {
        let mut first_error = None;
        for account in self.accounts()? {
            if let Err(e) = self.sync_account(account.id).await {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Stops every sync under way, for one started right after: when the
    /// network comes back, or on Retry, one may be stuck waiting on a dead
    /// connection. A stopped sync reports only that it stopped
    /// ([`Event::SyncStopped`]); the new one reports how it went.
    pub fn restart_syncs(&self) {
        self.sync_restart.notify_waiters();
    }

    pub async fn sync_account(&self, id: AccountId) -> Result<()> {
        // Listening before the sync starts, so a restart is never missed.
        let restart = self.sync_restart.notified();
        tokio::pin!(restart);
        restart.as_mut().enable();
        self.emit(Event::SyncStarted(id));
        let result = tokio::select! {
            result = self.sync_account_twice(id) => result,
            () = restart => {
                tracing::info!(account = id, "sync stopped, to start again");
                self.emit(Event::SyncStopped(id));
                return Ok(());
            }
        };
        match result {
            Ok(()) => {
                self.emit(Event::SyncFinished(id));
                Ok(())
            }
            Err(e) if e.is_network() => {
                tracing::info!(account = id, "sync: server not reachable: {e}");
                // The account's other pooled connections went the same way.
                locked(&self.pool).remove(&id);
                self.emit(Event::SyncOffline(id));
                Err(e)
            }
            Err(e) => {
                tracing::warn!(account = id, "sync failed: {e}");
                self.emit(Event::SyncFailed(id, e.to_string()));
                Err(e)
            }
        }
    }

    fn sync_lock(&self, id: AccountId) -> Arc<tokio::sync::Mutex<()>> {
        locked(&self.sync_locks).entry(id).or_default().clone()
    }

    /// Syncs, and once more when the server could not do it just now: only
    /// a second failure is worth telling.
    async fn sync_account_twice(&self, id: AccountId) -> Result<()> {
        match self.sync_account_inner(id).await {
            Err(e) if e.is_temporary() => {
                self.before_retry(id, &e).await;
                self.sync_account_inner(id).await
            }
            result => result,
        }
    }

    async fn sync_account_inner(&self, id: AccountId) -> Result<()> {
        let lock = self.sync_lock(id);
        let _guard = lock.lock().await;
        let account = locked(&self.db).account(id)?;
        let started = std::time::Instant::now();
        tracing::info!(
            account = id,
            host = account.config.imap.host,
            "sync started"
        );
        self.sync_contacts_now_and_then(id);
        self.check_filter(&account);
        let mut session = self.session(&account).await?;

        let remote = session.list_folders().await;
        let remote = match remote {
            Ok(r) => {
                self.release(id, session, &Ok(()));
                r
            }
            Err(e) => return Err(e),
        };
        locked(&self.db).replace_folders(id, &remote)?;
        self.emit(Event::MailboxChanged(id));

        // Inbox first so it is usable (and notifies) as early as possible.
        // Then a cheap STATUS for every other folder on the same connection;
        // only folders that really changed get a full sync, spread over a
        // few extra connections.
        let folders = self.folders(id)?;
        let (inboxes, rest): (Vec<&Folder>, Vec<&Folder>) = folders
            .iter()
            .partition(|f| f.role == Some(FolderRole::Inbox));
        let mut session = self.session(&account).await?;
        // Changes made offline go first, so the sync does not undo them.
        let replayed = self.replay_changes(&account, &mut session).await;
        if replayed.is_err() {
            self.release(id, session, &replayed);
            return replayed;
        }
        let condstore = self.has_condstore(id, &mut session).await;
        let mut full: Vec<&Folder> = Vec::new();
        let mut result = Ok(());
        for folder in inboxes.iter().chain(&rest) {
            match within(
                COMMAND_TIMEOUT,
                self.quick_sync(&mut session, id, folder, condstore),
            )
            .await
            {
                Ok(true) => {}
                Ok(false) if folder.role == Some(FolderRole::Inbox) => {
                    result = within(
                        FOLDER_TIMEOUT,
                        self.full_sync(&mut session, id, folder, condstore),
                    )
                    .await;
                    if let Err(e) = &result {
                        tracing::warn!(folder = folder.path, "inbox sync failed: {e}");
                        break;
                    }
                }
                Ok(false) => full.push(folder),
                Err(e) => {
                    tracing::warn!(folder = folder.path, "status check failed: {e}");
                    result = Err(e);
                    break;
                }
            }
        }
        self.release(id, session, &result);
        result?;

        if !full.is_empty() {
            let lanes = PARALLEL_SYNCS.min(full.len());
            let mut chunks: Vec<Vec<&Folder>> = vec![Vec::new(); lanes];
            for (i, folder) in full.into_iter().enumerate() {
                chunks[i % lanes].push(folder);
            }
            let results = futures::future::join_all(
                chunks
                    .iter()
                    .map(|chunk| self.sync_lane(&account, chunk, condstore)),
            )
            .await;
            if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
                tracing::warn!(account = id, "some folders did not sync: {e}");
            }
        }

        tracing::info!(
            account = id,
            folders = folders.len(),
            ms = started.elapsed().as_millis() as u64,
            "sync finished"
        );
        Ok(())
    }

    /// Syncs folders one after another on one connection.
    /// Syncs only the inbox; used when IDLE reports a change.
    pub async fn sync_inbox(&self, id: AccountId) -> Result<()> {
        // Its own line, so the database is not held during the sync.
        let inbox = locked(&self.db).folder_by_role(id, FolderRole::Inbox)?;
        match inbox {
            Some(inbox) => self.sync_only(id, &inbox).await,
            None => Ok(()),
        }
    }

    /// Syncs one folder, without waiting for the account's next sync.
    pub(super) async fn sync_only(&self, id: AccountId, folder: &Folder) -> Result<()> {
        let lock = self.sync_lock(id);
        let _guard = lock.lock().await;
        let account = locked(&self.db).account(id)?;
        let started = Instant::now();
        let mut session = self.session(&account).await?;
        let replayed = self.replay_changes(&account, &mut session).await;
        if replayed.is_err() {
            self.release(id, session, &replayed);
            return replayed;
        }
        let condstore = self.has_condstore(id, &mut session).await;
        let result = match within(
            COMMAND_TIMEOUT,
            self.quick_sync(&mut session, id, folder, condstore),
        )
        .await
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                within(
                    FOLDER_TIMEOUT,
                    self.full_sync(&mut session, id, folder, condstore),
                )
                .await
            }
            Err(e) => Err(e),
        };
        self.release(id, session, &result);
        tracing::debug!(
            account = id,
            folder = folder.path,
            ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "folder synced"
        );
        if result.is_ok() {
            self.emit(Event::Reached(id));
        }
        result
    }

    pub(super) async fn has_condstore(&self, id: AccountId, session: &mut Connection) -> bool {
        if let Some(known) = locked(&self.condstore).get(&id) {
            return *known;
        }
        let supported = session.tracks_changes().await.unwrap_or(false);
        locked(&self.condstore).insert(id, supported);
        supported
    }
}
