// SPDX-License-Identifier: GPL-3.0-only

//! Folders and how much of each is kept offline.

use super::*;

impl Db {
    /// Makes the account's folder list match `remote` (path, name, role),
    /// keeping ids of folders that still exist.
    pub fn replace_folders(
        &mut self,
        account_id: AccountId,
        remote: &[(String, String, Option<FolderRole>)],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO folders (account_id, path, name, role) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (account_id, path) DO UPDATE SET name = excluded.name, role = excluded.role",
            )?;
            for (path, name, role) in remote {
                upsert.execute(params![
                    account_id,
                    path,
                    name,
                    role.map(FolderRole::as_str)
                ])?;
            }
            let existing: Vec<(i64, String)> = tx
                .prepare("SELECT id, path FROM folders WHERE account_id = ?1")?
                .query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, path) in existing {
                if !remote.iter().any(|(p, _, _)| *p == path) {
                    tx.execute("DELETE FROM folders WHERE id = ?1", [id])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The folder at `from` is at `to` now, and those inside it with it:
    /// they keep their mail, colour and the rest. Gmail's labels on
    /// messages are renamed too, as a sync may not bring them again.
    pub fn rename_folder(
        &mut self,
        account_id: AccountId,
        from: &str,
        to: &str,
        separator: Option<&str>,
    ) -> Result<()> {
        use crate::imap::{decode_utf7, moved_path};
        let tx = self.conn.transaction()?;
        let folders: Vec<(i64, String)> = tx
            .prepare("SELECT id, path FROM folders WHERE account_id = ?1")?
            .query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, path) in folders {
            let Some(path) = moved_path(&path, from, to, separator) else {
                continue;
            };
            let name = separator
                .and_then(|s| path.rsplit(s).next())
                .unwrap_or(&path);
            tx.execute(
                "UPDATE folders SET path = ?2, name = ?3 WHERE id = ?1",
                params![id, path, decode_utf7(name)],
            )?;
        }
        let (from, to) = (decode_utf7(from), decode_utf7(to));
        let labelled: Vec<(i64, String)> = tx
            .prepare(
                "SELECT id, labels FROM messages WHERE labels <> '[]'
                 AND folder_id IN (SELECT id FROM folders WHERE account_id = ?1)",
            )?
            .query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, labels) in labelled {
            let mut labels: Vec<String> = serde_json::from_str(&labels).unwrap_or_default();
            let mut changed = false;
            for label in &mut labels {
                if let Some(new) = moved_path(label, &from, &to, separator) {
                    *label = new;
                    changed = true;
                }
            }
            if changed {
                tx.execute(
                    "UPDATE messages SET labels = ?2 WHERE id = ?1",
                    params![id, to_json(&labels)],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn folders(&self, account_id: AccountId) -> Result<Vec<Folder>> {
        let mut stmt = self.conn.prepare(
            "SELECT f.id, f.account_id, f.path, f.name, f.role,
                    (SELECT COUNT(*) FROM messages m WHERE m.folder_id = f.id
                     AND (m.unread OR f.role = 'drafts')),
                    f.color, f.keep, f.offline_bodies, f.favourite
             FROM folders f WHERE f.account_id = ?1",
        )?;
        let mut folders: Vec<Folder> = stmt
            .query_map([account_id], folder_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        folders.sort_by(|a, b| {
            FolderRole::rank(a.role)
                .cmp(&FolderRole::rank(b.role))
                .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
        });
        Ok(folders)
    }

    pub fn folder(&self, id: FolderId) -> Result<Folder> {
        self.conn
            .query_row(
                "SELECT f.id, f.account_id, f.path, f.name, f.role,
                        (SELECT COUNT(*) FROM messages m WHERE m.folder_id = f.id
                     AND (m.unread OR f.role = 'drafts')),
                        f.color, f.keep, f.offline_bodies, f.favourite
                 FROM folders f WHERE f.id = ?1",
                [id],
                folder_from_row,
            )
            .optional()?
            .ok_or(Error::NotFound("folder"))
    }

    /// Makes these folders the favourites, in this order, and no others.
    /// Folders that are gone are passed over.
    pub fn set_favourites(&mut self, ids: &[FolderId]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE folders SET favourite = NULL WHERE favourite IS NOT NULL",
            [],
        )?;
        {
            let mut place = tx.prepare("UPDATE folders SET favourite = ?2 WHERE id = ?1")?;
            for (i, id) in ids.iter().enumerate() {
                place.execute(params![id, i as i64])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Sets or clears (`None`) the colour of a folder or label.
    /// Sets how much of a folder is kept offline.
    pub fn set_folder_offline(&self, id: FolderId, offline: crate::models::Offline) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE folders SET keep = ?2, offline_bodies = ?3 WHERE id = ?1",
            params![id, offline.keep.to_sql(), offline.bodies],
        )?;
        if changed == 0 {
            return Err(Error::NotFound("folder"));
        }
        Ok(())
    }

    /// Keeps every folder of every account whole, except Junk, Trash and
    /// folders given a choice already: what the old "Download all older
    /// mail" switch did.
    pub fn keep_all_folders(&self) -> Result<()> {
        self.conn.execute(
            "UPDATE folders SET keep = 'all'
             WHERE keep IS NULL AND (role IS NULL OR role NOT IN ('junk', 'trash'))",
            [],
        )?;
        Ok(())
    }

    /// The date of a folder's oldest cached message.
    pub fn oldest_date(&self, folder_id: FolderId) -> Result<Option<DateTime<Utc>>> {
        let secs: Option<i64> = self.conn.query_row(
            "SELECT MIN(date) FROM messages WHERE folder_id = ?1",
            [folder_id],
            |r| r.get(0),
        )?;
        Ok(secs.and_then(|s| DateTime::from_timestamp(s, 0)))
    }
}
