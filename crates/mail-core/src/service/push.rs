// SPDX-License-Identifier: GPL-3.0-only

//! New mail pushed by the server (IMAP IDLE), with polling as a fallback.

use super::*;

impl MailService {
    /// Starts watching every account's inbox. Must be called from within
    /// the tokio runtime.
    pub fn watch_all(&self) {
        for account in self.accounts().unwrap_or_default() {
            self.watch(account.id);
        }
    }

    /// Starts a background task that keeps an IDLE connection on the
    /// account's inbox and syncs it as soon as the server reports a change.
    pub fn watch(&self, id: AccountId) {
        let mut watchers = locked(&self.watchers);
        if watchers.get(&id).is_some_and(|h| !h.is_finished()) {
            return;
        }
        let service = self.clone();
        watchers.insert(
            id,
            tokio::spawn(async move { service.watch_loop(id).await }),
        );
    }

    /// Sets how much of a folder is kept on this computer. Mail already
    /// downloaded stays; more is fetched on the next sync.
    pub fn set_folder_offline(&self, id: FolderId, offline: Offline) -> Result<()> {
        let account = {
            let db = locked(&self.db);
            db.set_folder_offline(id, offline)?;
            db.folder(id)?.account_id
        };
        self.emit(Event::MailboxChanged(account));
        Ok(())
    }

    /// Keeps every folder whole (except Junk and Trash): what the old
    /// "Download all older mail" switch did, for those who had it on.
    pub fn keep_all_folders(&self) -> Result<()> {
        locked(&self.db).keep_all_folders()
    }

    /// Part of a folder's older mail (headers), as far back as the folder's
    /// offline choice asks for: a few thousand messages per sync.
    pub(super) async fn backfill(
        &self,
        session: &mut Connection,
        account: AccountId,
        folder: &Folder,
    ) {
        const BATCH: u32 = 500;
        const BATCHES_PER_SYNC: usize = 10;
        let cutoff = match folder.offline.keep {
            Keep::Newest => return,
            Keep::All => None,
            Keep::Days(days) => Some(chrono::Utc::now() - chrono::Duration::days(i64::from(days))),
        };
        let reached = |service: &Self| {
            cutoff.is_some_and(|cutoff| {
                locked(&service.db)
                    .oldest_date(folder.id)
                    .ok()
                    .flatten()
                    .is_some_and(|oldest| oldest <= cutoff)
            })
        };
        let mut fetched_any = false;
        for _ in 0..BATCHES_PER_SYNC {
            if reached(self) {
                break;
            }
            match session.download_older(&self.db, folder, BATCH).await {
                Ok((fetched, have, total)) => {
                    if fetched == 0 {
                        break;
                    }
                    fetched_any = true;
                    self.emit(Event::Backfill(account, folder.name.clone(), have, total));
                    if have >= total {
                        break;
                    }
                }
                Err(e) => {
                    tracing::debug!(folder = folder.path, "older mail not downloaded: {e}");
                    break;
                }
            }
        }
        if fetched_any {
            self.emit(Event::MailboxChanged(account));
        }
    }

    /// Downloads the bodies of a folder's cached messages, newest first,
    /// when the folder is kept offline with bodies. Some hundreds per sync,
    /// so a large folder fills in over a few syncs.
    pub(super) async fn download_bodies(
        &self,
        session: &mut Connection,
        account: AccountId,
        folder: &Folder,
    ) {
        const BATCH: usize = 25;
        const PER_SYNC: usize = 400;
        if !folder.offline.bodies {
            return;
        }
        // Messages too large to fetch are skipped over, not asked for again
        // and again.
        let mut skipped = 0;
        let mut stored = 0;
        while stored + skipped < PER_SYNC {
            let missing = match locked(&self.db).missing_bodies_from(folder.id, skipped, BATCH) {
                Ok(m) if !m.is_empty() => m,
                _ => break,
            };
            let uids: Vec<u32> = missing.iter().map(|(_, uid)| *uid).collect();
            let bodies = match session.fetch_offline_bodies(&folder.path, &uids).await {
                Ok(b) => b,
                Err(e) => {
                    tracing::debug!(folder = folder.path, "bodies not downloaded: {e}");
                    break;
                }
            };
            let mut got = 0;
            for (uid, raw) in bodies {
                if let Some((id, _)) = missing.iter().find(|(_, u)| *u == uid)
                    && self.store_body(*id, &raw).is_ok()
                {
                    got += 1;
                }
            }
            stored += got;
            skipped += missing.len() - got;
        }
        if stored > 0 {
            tracing::debug!(folder = folder.path, stored, "bodies kept offline");
            self.emit(Event::MailboxChanged(account));
        }
    }
}
