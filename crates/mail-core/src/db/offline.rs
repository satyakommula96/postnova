// SPDX-License-Identifier: GPL-3.0-only

//! Changes made offline, queued for the server.

use super::*;

impl Db {
    /// Keeps a change to send when the server can be reached again.
    pub fn queue_change(
        &self,
        folder_id: FolderId,
        uids: &[u32],
        change: &crate::models::PendingChange,
    ) -> Result<()> {
        let validity = self.uid_validity(folder_id)?;
        self.conn.execute(
            "INSERT INTO pending_changes (folder_id, uid_validity, uids, change)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                folder_id,
                validity,
                serde_json::to_string(uids).map_err(|e| Error::Message(e.to_string()))?,
                serde_json::to_string(change).map_err(|e| Error::Message(e.to_string()))?
            ],
        )?;
        Ok(())
    }

    /// An account's waiting changes, oldest first: (id, folder, UIDVALIDITY
    /// when queued, UIDs, change).
    #[allow(clippy::type_complexity)]
    pub fn pending_changes(
        &self,
        account_id: AccountId,
    ) -> Result<
        Vec<(
            i64,
            Folder,
            Option<u32>,
            Vec<u32>,
            crate::models::PendingChange,
        )>,
    > {
        let rows: Vec<(i64, FolderId, Option<u32>, String, String)> = self
            .conn
            .prepare(
                "SELECT p.id, p.folder_id, p.uid_validity, p.uids, p.change
                 FROM pending_changes p JOIN folders f ON f.id = p.folder_id
                 WHERE f.account_id = ?1 ORDER BY p.id",
            )?
            .query_map([account_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, folder, validity, uids, change) in rows {
            match (serde_json::from_str(&uids), serde_json::from_str(&change)) {
                (Ok(uids), Ok(change)) => {
                    out.push((id, self.folder(folder)?, validity, uids, change));
                }
                // Written by a newer version, or damaged: of no use.
                _ => self.done_change(id)?,
            }
        }
        Ok(out)
    }

    /// How many changes wait to be sent.
    pub fn pending_count(&self) -> Result<u32> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM pending_changes", [], |r| r.get(0))?)
    }

    pub fn done_change(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM pending_changes WHERE id = ?1", [id])?;
        Ok(())
    }

    /// UIDs a waiting move or delete takes out of a folder: a sync must not
    /// bring them back before the change reaches the server.
    pub fn pending_removals(&self, folder_id: FolderId) -> Result<std::collections::HashSet<u32>> {
        let rows: Vec<(String, String)> = self
            .conn
            .prepare("SELECT uids, change FROM pending_changes WHERE folder_id = ?1")?
            .query_map([folder_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = std::collections::HashSet::new();
        for (uids, change) in rows {
            let change: Option<crate::models::PendingChange> = serde_json::from_str(&change).ok();
            if change.is_some_and(|c| c.removes()) {
                out.extend(serde_json::from_str::<Vec<u32>>(&uids).unwrap_or_default());
            }
        }
        Ok(out)
    }
}
