// SPDX-License-Identifier: GPL-3.0-only

//! The outbox: messages waiting to be sent, retried until they go.

use super::*;

impl MailService {
    /// Keeps `out` in the outbox, sent from `account` at `send_at` (now, for
    /// a message that could not go out yet).
    pub fn queue_message(
        &self,
        account: AccountId,
        out: &Outgoing,
        send_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<i64> {
        let id = locked(&self.db).queue(account, out, send_at)?;
        tracing::info!(id, at = %send_at, "message queued");
        self.emit(Event::OutboxChanged);
        self.outbox_wake.notify_one();
        Ok(id)
    }

    /// Sends `out` now; when the server cannot be reached, keeps it in the
    /// outbox to try again. `Ok(true)` when it was queued.
    pub async fn send_or_queue(&self, account: AccountId, out: Outgoing) -> Result<bool> {
        match self.send(account, out.clone()).await {
            Ok(()) => Ok(false),
            Err(e) if e.is_retryable() => {
                tracing::info!("could not send now, keeping it in the outbox: {e}");
                let now = chrono::Utc::now();
                let id = locked(&self.db).queue(account, &out, now)?;
                locked(&self.db).queue_failed(
                    id,
                    &e.to_string(),
                    now + chrono::Duration::seconds(60),
                )?;
                self.emit(Event::OutboxChanged);
                self.outbox_wake.notify_one();
                Ok(true)
            }
            // Not queued: it may already have been delivered.
            Err(e) if e.may_have_been_sent() => Err(Error::Message(format!(
                "{e}. The message may have been sent anyway: check Sent before sending it again."
            ))),
            Err(e) => Err(e),
        }
    }

    /// Messages waiting to be sent.
    pub fn outbox(&self) -> Result<Vec<crate::db::Queued>> {
        locked(&self.reads).outbox()
    }

    /// Takes a message out of the outbox, returning it (to edit).
    pub fn unqueue(&self, id: i64) -> Result<Option<crate::db::Queued>> {
        let db = locked(&self.db);
        let item = db.outbox()?.into_iter().find(|q| q.id == id);
        db.unqueue(id)?;
        drop(db);
        self.emit(Event::OutboxChanged);
        Ok(item)
    }

    /// Sends a queued message at once (or tries again after a failure).
    pub fn send_queued_now(&self, id: i64) -> Result<()> {
        locked(&self.db).queue_now(id)?;
        self.outbox_wake.notify_one();
        Ok(())
    }

    /// Starts the task that sends due outbox messages, retrying ones that
    /// could not reach the server. Must be called from within the tokio
    /// runtime; later calls do nothing.
    pub fn run_outbox(&self) {
        use std::sync::atomic::Ordering;
        if self.outbox_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move { service.outbox_loop().await });
    }

    async fn outbox_loop(&self) {
        const LONGEST_WAIT: Duration = Duration::from_secs(60);
        loop {
            let now = chrono::Utc::now();
            let items = self.outbox().unwrap_or_default();
            for item in items
                .iter()
                .filter(|q| q.send_at <= now && q.next_try <= now)
            {
                let subject = item.message.subject.clone();
                match self.send(item.account, item.message.clone()).await {
                    Ok(()) => {
                        let _ = locked(&self.db).unqueue(item.id);
                        tracing::info!(id = item.id, "queued message sent");
                        self.emit(Event::OutboxSent(item.account, subject));
                    }
                    Err(e) => {
                        // Network trouble: try again, less and less often.
                        // A rejection waits for the user (Send now, or edit).
                        // A send that broke part-way may have been delivered:
                        // never repeated without the user.
                        let wait = if e.is_retryable() {
                            chrono::Duration::seconds((60_i64 << item.attempts.min(6)).min(3600))
                        } else {
                            chrono::Duration::days(365 * 100)
                        };
                        let note = if e.may_have_been_sent() {
                            format!(
                                "{e}. It may have been sent anyway: check Sent before Send now."
                            )
                        } else {
                            e.to_string()
                        };
                        tracing::warn!(
                            id = item.id,
                            retry = e.is_retryable(),
                            "queued message not sent: {e}"
                        );
                        let _ = locked(&self.db).queue_failed(
                            item.id,
                            &note,
                            chrono::Utc::now() + wait,
                        );
                    }
                }
                self.emit(Event::OutboxChanged);
            }
            // Sleep until the next message is due, or something changes.
            let next = self
                .outbox()
                .unwrap_or_default()
                .iter()
                .map(|q| q.send_at.max(q.next_try))
                .min();
            let wait = next
                .map(|at| (at - chrono::Utc::now()).to_std().unwrap_or_default())
                .unwrap_or(LONGEST_WAIT)
                .min(LONGEST_WAIT);
            let _ = tokio::time::timeout(wait, self.outbox_wake.notified()).await;
        }
    }

    /// Drops every pooled connection: after the computer wakes up they are
    /// likely dead. Done before the wake-up's syncs start, so none of them
    /// takes one first.
    pub fn forget_connections(&self) {
        locked(&self.pool).clear();
    }

    /// Restarts every inbox watcher, e.g. after the computer wakes up: an
    /// IDLE connection from before suspend may be silently dead.
    pub fn rewatch_all(&self) {
        // The network is probably back: try waiting messages too.
        self.outbox_wake.notify_one();
        // Pooled connections are as likely dead. One used in the last
        // minute is reused unchecked, so the next sync would wait out the
        // read timeout on it and report being offline again.
        locked(&self.pool).clear();
        for account in self.accounts().unwrap_or_default() {
            self.unwatch(account.id);
            self.watch(account.id);
        }
    }

    pub fn unwatch(&self, id: AccountId) {
        if let Some(handle) = locked(&self.watchers).remove(&id) {
            handle.abort();
            tracing::debug!(account = id, "stopped watching");
        }
    }

    pub(super) async fn watch_loop(&self, id: AccountId) {
        let mut backoff = RECONNECT_MIN;
        loop {
            let started = Instant::now();
            match self.watch_once(id).await {
                Ok(()) => tracing::debug!(account = id, "watch connection ended"),
                Err(Error::NotFound("account")) => return,
                // Waited for the folder list: try again at once.
                Err(Error::NotFound("inbox")) => continue,
                Err(e) => tracing::warn!(
                    account = id,
                    retry_s = backoff.as_secs(),
                    "inbox watch failed: {e}"
                ),
            }
            if started.elapsed() > Duration::from_secs(120) {
                backoff = RECONNECT_MIN;
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    }

    async fn watch_once(&self, id: AccountId) -> Result<()> {
        // Listened to first, so a folder list made in between is not missed.
        let mut events = self.subscribe();
        let account = locked(&self.db).account(id)?;
        let Some(inbox) = locked(&self.db).folder_by_role(id, FolderRole::Inbox)? else {
            // Folders not listed yet (a new account): start as soon as the
            // first sync lists them, rather than after a fixed wait.
            let _ = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    match events.recv().await {
                        Ok(Event::MailboxChanged(a)) if a == id => return,
                        Err(broadcast::error::RecvError::Closed) => return,
                        _ => {}
                    }
                }
            })
            .await;
            return Err(Error::NotFound("inbox"));
        };
        // A dedicated connection: one waiting for changes cannot do other
        // work. It is silent while waiting, so its commands are timed one by
        // one.
        let credential = self.credential(&account).await?;
        let mut session = Connection::connect_with(&account.config, &credential, None).await?;

        let push = within(COMMAND_TIMEOUT, session.supports_push()).await?;
        // Said before the inbox sync below, which may have to wait for a
        // sync stuck on a dead connection.
        self.emit(Event::Reached(id));
        if !push {
            tracing::info!(
                account = id,
                every_s = POLL_INTERVAL.as_secs(),
                "server has no IDLE; polling inbox"
            );
            drop(session);
            loop {
                tokio::time::sleep(POLL_INTERVAL).await;
                self.sync_inbox(id).await?;
            }
        }

        within(COMMAND_TIMEOUT, session.watch(&inbox.path)).await?;
        tracing::info!(account = id, "watching inbox with IDLE");
        // IDLE reports only changes from now on: catch up on mail that came
        // while this connection was being set up (at start, after a dropped
        // connection, after waking up).
        if let Err(e) = self.sync_inbox(id).await {
            tracing::warn!(account = id, "inbox catch-up before IDLE failed: {e}");
        }
        loop {
            let change;
            (session, change) = session
                .wait_for_change(IDLE_REFRESH, COMMAND_TIMEOUT)
                .await?;
            match change {
                Change::Changed => {
                    tracing::debug!(account = id, "IDLE: inbox changed");
                    tokio::time::sleep(IDLE_DEBOUNCE).await;
                    if let Err(e) = self.sync_inbox(id).await {
                        tracing::warn!(account = id, "inbox sync after IDLE failed: {e}");
                    }
                }
                Change::Quiet => tracing::debug!(account = id, "IDLE refresh"),
            }
        }
    }

    /// Fully syncs folders one after another on one connection.
    pub(super) async fn sync_lane(
        &self,
        account: &Account,
        folders: &[&Folder],
        condstore: bool,
    ) -> Result<()> {
        let mut session = self.session(account).await?;
        let mut result = Ok(());
        for folder in folders {
            result = within(
                FOLDER_TIMEOUT,
                self.full_sync(&mut session, account.id, folder, condstore),
            )
            .await;
            if let Err(e) = &result {
                tracing::warn!(folder = folder.path, "folder sync failed: {e}");
                if !matches!(e, Error::Imap(async_imap::error::Error::No(_))) {
                    break; // the connection is probably gone
                }
                if e.is_temporary() {
                    // This connection may go on failing; the folder is
                    // synced next time.
                    self.before_retry(account.id, e).await;
                    session = self.session(account).await?;
                }
                result = Ok(());
            }
        }
        self.release(account.id, session, &result);
        result
    }

    /// Handles a folder with STATUS alone when possible. Returns false when
    /// it needs a full sync (new or removed messages, or no CONDSTORE).
    ///
    /// Gmail's mod-sequence is account-wide, so it moves whenever anything
    /// changes anywhere; same UIDNEXT and count then means only flags can
    /// differ, which CHANGEDSINCE fetches cheaply.
    pub(super) async fn quick_sync(
        &self,
        session: &mut Connection,
        account: AccountId,
        folder: &Folder,
        condstore: bool,
    ) -> Result<bool> {
        if !condstore {
            return Ok(false);
        }
        let now = session.folder_state(folder, condstore).await?;
        let before = locked(&self.db).folder_state(folder.id)?;
        let Some(since) = before.modseq else {
            return Ok(false);
        };
        if now.uid_next != before.uid_next
            || now.messages != before.messages
            || now.modseq.is_none()
        {
            return Ok(false);
        }
        if now.modseq != Some(since) {
            let changed = session.sync_changes_since(&self.db, folder, since).await?;
            if changed > 0 {
                self.emit(Event::MailboxChanged(account));
            }
        } else {
            tracing::debug!(folder = folder.path, "unchanged, skipped");
        }
        // Older mail is fetched even when nothing changed: otherwise turning
        // on full history would do nothing for a quiet folder until new mail
        // arrived in it.
        let missing = now.messages.is_some_and(|total| {
            (locked(&self.db).uids(folder.id).map_or(0, |u| u.len()) as u32) < total
        });
        locked(&self.db).set_folder_state(folder.id, now)?;
        if missing {
            self.backfill(session, account, folder).await;
        }
        self.download_bodies(session, account, folder).await;
        Ok(true)
    }

    /// Full sync, then records the server state for the next quick check.
    pub(super) async fn full_sync(
        &self,
        session: &mut Connection,
        account: AccountId,
        folder: &Folder,
        condstore: bool,
    ) -> Result<()> {
        let now = session.folder_state(folder, condstore).await?;
        let since = locked(&self.db).folder_state(folder.id)?.modseq;
        // With CONDSTORE only the newest messages' flags are re-read; flag
        // changes to older ones since the last sync come from CHANGEDSINCE.
        let changes_since = since.filter(|_| condstore);
        self.sync_one(session, account, folder, changes_since.is_some())
            .await?;
        if let Some(since) = changes_since
            && session.sync_changes_since(&self.db, folder, since).await? > 0
        {
            self.emit(Event::MailboxChanged(account));
        }
        // Changes after the STATUS show up as a difference next time.
        locked(&self.db).set_folder_state(folder.id, now)?;
        Ok(())
    }

    async fn sync_one(
        &self,
        session: &mut Connection,
        account: AccountId,
        folder: &Folder,
        recent_flags: bool,
    ) -> Result<()> {
        // Never synced (no UIDVALIDITY recorded yet): its mail is the initial
        // download, not new mail. An empty folder that was synced before
        // still announces its first arrival.
        let first_sync = locked(&self.db).uid_validity(folder.id)?.is_none();
        let new = session.sync_folder(&self.db, folder, recent_flags).await?;
        if new > 0 {
            self.emit(Event::MailboxChanged(account));
        }
        self.backfill(session, account, folder).await;
        self.download_bodies(session, account, folder).await;
        match folder.role {
            Some(FolderRole::Inbox) => {
                // Bodies first, so notifications can show a preview.
                self.prefetch(session, folder).await;
                self.emit(Event::MailboxChanged(account));
            }
            // The user's own folders (and Gmail labels) report new mail
            // too; the app notifies for the ones it was asked to.
            None => {}
            Some(_) => return Ok(()),
        }
        let quiet = if folder.role == Some(FolderRole::Inbox) {
            self.sort_new_mail(account, folder)?
        } else {
            Default::default()
        };
        if new > 0 && !first_sync {
            let mut fresh: Vec<MessageSummary> = self
                .messages(folder.id, new)?
                .into_iter()
                .filter(|m| m.unread && !quiet.contains(&m.id))
                .collect();
            // Blocked senders' new mail goes to Junk, without a notice:
            // here, when the server does not do it itself.
            if folder.role == Some(FolderRole::Inbox)
                && !locked(&self.server_filters).contains(&account)
            {
                let blocked = locked(&self.db).blocked_senders()?;
                let (junk, kept): (Vec<_>, Vec<_>) = fresh
                    .into_iter()
                    .partition(|m| crate::models::is_blocked(&blocked, &m.from.email));
                fresh = kept;
                if !junk.is_empty() {
                    let ids: Vec<MessageId> = junk.iter().map(|m| m.id).collect();
                    tracing::info!(
                        account,
                        count = ids.len(),
                        "mail from blocked senders to junk"
                    );
                    let service = self.clone();
                    tokio::spawn(async move {
                        if let Err(e) = service.move_messages(&ids, Destination::Junk).await {
                            tracing::warn!("could not move blocked mail to junk: {e}");
                        }
                    });
                }
            }
            if !fresh.is_empty() {
                tracing::info!(account, count = fresh.len(), "new mail");
                self.emit(Event::NewMail(account, fresh));
            }
        }
        Ok(())
    }

    async fn prefetch(&self, session: &mut Connection, folder: &Folder) {
        let Ok(missing) = locked(&self.db).missing_bodies(folder.id, PREFETCH_BODIES) else {
            return;
        };
        if missing.is_empty() {
            return;
        }
        let uids: Vec<u32> = missing.iter().map(|(_, uid)| *uid).collect();
        match session.fetch_raw_many(&folder.path, &uids).await {
            Ok(bodies) => {
                for (uid, raw) in bodies {
                    if let Some((id, _)) = missing.iter().find(|(_, u)| *u == uid) {
                        let _ = self.store_body(*id, &raw);
                    }
                }
            }
            Err(e) => tracing::debug!(folder = folder.path, "prefetch failed: {e}"),
        }
    }

    pub(super) fn store_body(&self, id: MessageId, raw: &[u8]) -> Result<MessageBody> {
        let body = parse::body(id, raw);
        let db = locked(&self.db);
        db.store_body(id, raw, &parse::preview(&body.text), &body.text)?;
        db.set_has_attachments(id, !body.attachments.is_empty())?;
        // A key the sender announced, kept for when the user writes to
        // them encrypted. Not from junk: anyone can claim any address.
        if let Some(announced) = crate::autocrypt::from_message(raw)
            && let Ok(summary) = db.message(id)
            && db
                .folder(summary.folder_id)
                .is_ok_and(|f| f.role != Some(FolderRole::Junk))
            && let Err(e) = db.remember_autocrypt(&announced, summary.date)
        {
            tracing::debug!("could not keep an Autocrypt key: {e}");
        }
        Ok(body)
    }
}
