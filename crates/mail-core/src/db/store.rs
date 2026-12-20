// SPDX-License-Identifier: GPL-3.0-only

//! Folder sync state and the messages a sync stores.

use super::*;

impl Db {
    pub fn set_folder_color(&self, id: FolderId, color: Option<[u8; 3]>) -> Result<()> {
        let value =
            color.map(|[r, g, b]| (i64::from(r) << 16) | (i64::from(g) << 8) | i64::from(b));
        let changed = self.conn.execute(
            "UPDATE folders SET color = ?2 WHERE id = ?1",
            params![id, value],
        )?;
        if changed == 0 {
            return Err(Error::NotFound("folder"));
        }
        Ok(())
    }

    pub fn folder_by_role(
        &self,
        account_id: AccountId,
        role: FolderRole,
    ) -> Result<Option<Folder>> {
        Ok(self
            .folders(account_id)?
            .into_iter()
            .find(|f| f.role == Some(role)))
    }

    pub fn uid_validity(&self, folder_id: FolderId) -> Result<Option<u32>> {
        Ok(self
            .conn
            .query_row(
                "SELECT uid_validity FROM folders WHERE id = ?1",
                [folder_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Records the folder's UIDVALIDITY. If it changed, the cached messages
    /// are no longer valid and are dropped.
    pub fn set_uid_validity(&self, folder_id: FolderId, validity: u32) -> Result<()> {
        if let Some(old) = self.uid_validity(folder_id)?
            && old != validity
        {
            self.conn
                .execute("DELETE FROM messages WHERE folder_id = ?1", [folder_id])?;
        }
        self.conn.execute(
            "UPDATE folders SET uid_validity = ?2 WHERE id = ?1",
            params![folder_id, validity],
        )?;
        Ok(())
    }

    /// (UIDNEXT, HIGHESTMODSEQ, message count) from the last complete sync.
    pub fn folder_state(&self, id: FolderId) -> Result<FolderState> {
        Ok(self.conn.query_row(
            "SELECT uid_next, modseq, message_count FROM folders WHERE id = ?1",
            [id],
            |r| {
                Ok(FolderState {
                    uid_next: r.get(0)?,
                    modseq: r.get::<_, Option<i64>>(1)?.map(|m| m as u64),
                    messages: r.get(2)?,
                })
            },
        )?)
    }

    pub fn set_folder_state(&self, id: FolderId, state: FolderState) -> Result<()> {
        self.conn.execute(
            "UPDATE folders SET uid_next = ?2, modseq = ?3, message_count = ?4 WHERE id = ?1",
            params![
                id,
                state.uid_next,
                state.modseq.map(|m| m as i64),
                state.messages
            ],
        )?;
        Ok(())
    }

    pub fn max_uid(&self, folder_id: FolderId) -> Result<Option<u32>> {
        Ok(self.conn.query_row(
            "SELECT MAX(uid) FROM messages WHERE folder_id = ?1",
            [folder_id],
            |r| r.get(0),
        )?)
    }

    pub fn uids(&self, folder_id: FolderId) -> Result<Vec<u32>> {
        let mut stmt = self
            .conn
            .prepare("SELECT uid FROM messages WHERE folder_id = ?1")?;
        Ok(stmt
            .query_map([folder_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Adds new messages (existing ones only get their flags updated) and
    /// files each into a conversation.
    pub fn insert_messages(&mut self, folder_id: FolderId, messages: &[NewMessage]) -> Result<()> {
        let account_id: AccountId = self.conn.query_row(
            "SELECT account_id FROM folders WHERE id = ?1",
            [folder_id],
            |r| r.get(0),
        )?;
        let tx = self.conn.transaction()?;
        for m in messages {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2",
                    params![folder_id, m.uid],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                tx.execute(
                    "UPDATE messages SET unread = ?2, flagged = ?3, answered = ?4, labels = ?5 WHERE id = ?1",
                    params![id, m.unread, m.flagged, m.answered, to_json(&m.labels)],
                )?;
                continue;
            }
            let threading = super::Threading {
                message_id: m.message_id.as_deref(),
                references: &m.references,
                subject: &m.subject,
                key: m.thread_key.clone(),
            };
            let thread_key = resolve_thread(&tx, account_id, &threading)?;
            tx.execute(
                "INSERT INTO messages
                   (folder_id, uid, message_id, subject, from_addr, to_addr, cc_addr, date, unread, flagged, thread_key,
                    answered, has_attachments, labels)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    folder_id,
                    m.uid,
                    m.message_id,
                    m.subject,
                    to_json(&m.from),
                    to_json(&m.to),
                    to_json(&m.cc),
                    m.date.timestamp(),
                    m.unread,
                    m.flagged,
                    thread_key,
                    m.answered,
                    m.has_attachments,
                    to_json(&m.labels),
                ],
            )?;
            let row = tx.last_insert_rowid();
            let sent: bool = tx.query_row(
                "SELECT COALESCE(role, '') = 'sent' FROM folders WHERE id = ?1",
                [folder_id],
                |r| r.get(0),
            )?;
            note_contacts(&tx, &m.from, &m.to, &m.cc, m.date.timestamp(), sent)?;
            for r in &m.references {
                tx.execute(
                    "INSERT INTO refs (message_id, ref) VALUES (?1, ?2)",
                    params![row, r],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Applies server flags to cached messages, by UID. Only messages whose
    /// flags changed are written: a sync sends every message's flags, and
    /// one statement per message held the database (and the window waiting
    /// on it) for tens of milliseconds on a large folder.
    pub fn update_flags(&mut self, folder_id: FolderId, flags: &[(u32, Flags)]) -> Result<()> {
        type Cached = (bool, bool, bool, Option<String>);
        let cached: std::collections::HashMap<u32, Cached> = self
            .conn
            .prepare(
                "SELECT uid, unread, flagged, answered, labels FROM messages WHERE folder_id = ?1",
            )?
            .query_map([folder_id], |r| {
                Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let changed: Vec<(u32, &Flags, Option<String>)> = flags
            .iter()
            .filter_map(|(uid, f)| {
                let labels = f.labels.as_ref().map(to_json);
                let (unread, flagged, answered, old_labels) = cached.get(uid)?;
                let same = *unread == f.unread
                    && *flagged == f.flagged
                    && *answered == f.answered
                    && (labels.is_none() || labels == *old_labels);
                (!same).then_some((*uid, f, labels))
            })
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE messages SET unread = ?3, flagged = ?4, answered = ?5,
                        labels = COALESCE(?6, labels)
                 WHERE folder_id = ?1 AND uid = ?2",
            )?;
            for (uid, f, labels) in changed {
                stmt.execute(params![
                    folder_id, uid, f.unread, f.flagged, f.answered, labels
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Drops cached messages whose UIDs are not in `keep`.
    pub fn retain_uids(
        &mut self,
        folder_id: FolderId,
        keep: &std::collections::HashSet<u32>,
    ) -> Result<usize> {
        let gone: Vec<u32> = self
            .uids(folder_id)?
            .into_iter()
            .filter(|u| !keep.contains(u))
            .collect();
        let tx = self.conn.transaction()?;
        for uid in &gone {
            tx.execute(
                "DELETE FROM messages WHERE folder_id = ?1 AND uid = ?2",
                params![folder_id, uid],
            )?;
        }
        tx.commit()?;
        Ok(gone.len())
    }
}
