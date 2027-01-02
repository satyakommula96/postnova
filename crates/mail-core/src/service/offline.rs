// SPDX-License-Identifier: GPL-3.0-only

//! Changes made offline, replayed once the server can be reached.

use super::*;

impl MailService {
    /// How many changes wait for the server.
    pub fn pending_count(&self) -> Result<u32> {
        locked(&self.reads).pending_count()
    }

    /// Sends the account's changes made while offline, oldest first. Stops
    /// at a network error (they wait for the next sync), and keeps those the
    /// server cannot make just now; a change it refuses is dropped, as the
    /// next sync shows the server's state.
    pub(super) async fn replay_changes(
        &self,
        account: &Account,
        session: &mut Connection,
    ) -> Result<()> {
        let pending = locked(&self.db).pending_changes(account.id)?;
        if pending.is_empty() {
            return Ok(());
        }
        tracing::info!(
            account = account.id,
            count = pending.len(),
            "sending changes made offline"
        );
        for (id, folder, validity, uids, change) in pending {
            let now = locked(&self.db).uid_validity(folder.id)?;
            // The folder was renumbered: these UIDs mean other messages now.
            if validity.is_some() && now.is_some() && validity != now {
                locked(&self.db).done_change(id)?;
                continue;
            }
            let result = match change {
                PendingChange::Flag { flag, on } => {
                    let flag = match flag {
                        PendingFlag::Seen => Flag::Seen,
                        PendingFlag::Flagged => Flag::Flagged,
                        PendingFlag::Answered => Flag::Answered,
                    };
                    session.set_flag(&folder.path, &uids, flag, on).await
                }
                PendingChange::Move(dest) => {
                    self.move_group(session, account, &folder, &uids, dest.into())
                        .await
                }
                PendingChange::Delete => self.delete_group(session, account, &folder, &uids).await,
            };
            match result {
                Err(e) if e.is_network() => return Err(e),
                Err(e) if e.is_temporary() => {
                    tracing::info!(folder = folder.path, "a change waits for later: {e}");
                    continue;
                }
                Err(e) => tracing::warn!(
                    folder = folder.path,
                    "a change made offline was refused: {e}"
                ),
                Ok(()) => {}
            }
            locked(&self.db).done_change(id)?;
        }
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Keeps a change for later when `result` failed for want of a
    /// network, or the server could not make it just now; it counts as done
    /// then.
    pub(super) fn queue_if_offline(
        &self,
        result: Result<()>,
        folder: FolderId,
        uids: &[u32],
        change: PendingChange,
    ) -> Result<bool> {
        match result {
            Ok(()) => Ok(false),
            Err(e) if e.is_network() || e.is_temporary() => {
                tracing::info!(folder, count = uids.len(), "change kept to send later: {e}");
                locked(&self.db).queue_change(folder, uids, &change)?;
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }
}
