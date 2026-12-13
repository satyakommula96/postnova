// SPDX-License-Identifier: GPL-3.0-only

//! Flags and other per-message state.

use super::*;

impl Db {
    pub fn delete_messages(&mut self, ids: &[MessageId]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for id in ids {
            tx.execute("DELETE FROM messages WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_unread(&self, id: MessageId, unread: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET unread = ?2 WHERE id = ?1",
            params![id, unread],
        )?;
        Ok(())
    }

    pub fn set_answered(&self, id: MessageId, answered: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET answered = ?2 WHERE id = ?1",
            params![id, answered],
        )?;
        Ok(())
    }

    pub fn set_has_attachments(&self, id: MessageId, has: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET has_attachments = ?2 WHERE id = ?1",
            params![id, has],
        )?;
        Ok(())
    }

    /// UIDs of the cached messages in a folder with this Message-ID.
    pub fn uids_with_message_id(&self, folder: FolderId, message_id: &str) -> Result<Vec<u32>> {
        let id = crate::parse::normalize_id(message_id);
        let mut stmt = self.conn.prepare(
            "SELECT uid, message_id FROM messages WHERE folder_id = ?1 AND message_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([folder], |r| {
            Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (uid, value) = row?;
            if crate::parse::normalize_id(&value) == id {
                out.push(uid);
            }
        }
        Ok(out)
    }

    /// Cached copies of the message with this Message-ID in an account.
    pub fn ids_by_message_id(
        &self,
        account: AccountId,
        message_id: &str,
    ) -> Result<Vec<MessageId>> {
        let id = crate::parse::normalize_id(message_id);
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.message_id FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE f.account_id = ?1 AND m.message_id IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![account], |r| {
            Ok((r.get::<_, MessageId>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (mid, value) = row?;
            if crate::parse::normalize_id(&value) == id {
                out.push(mid);
            }
        }
        Ok(out)
    }

    pub fn set_flagged(&self, id: MessageId, flagged: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET flagged = ?2 WHERE id = ?1",
            params![id, flagged],
        )?;
        Ok(())
    }

    /// Messages without a cached body, newest first.
    /// Like [`Self::missing_bodies`], from the `skip`th on.
    pub fn missing_bodies_from(
        &self,
        folder_id: FolderId,
        skip: usize,
        limit: usize,
    ) -> Result<Vec<(MessageId, u32)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.uid FROM messages m LEFT JOIN bodies b ON b.message_id = m.id
             WHERE m.folder_id = ?1 AND b.message_id IS NULL ORDER BY m.date DESC
             LIMIT ?3 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![folder_id, skip as i64, limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn missing_bodies(
        &self,
        folder_id: FolderId,
        limit: usize,
    ) -> Result<Vec<(MessageId, u32)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.uid FROM messages m LEFT JOIN bodies b ON b.message_id = m.id
             WHERE m.folder_id = ?1 AND b.message_id IS NULL ORDER BY m.date DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![folder_id, limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps the key `announced` in a message sent at `date`, unless a
    /// newer message from the address announced one already.
    pub fn remember_autocrypt(
        &self,
        announced: &crate::autocrypt::Announced,
        date: DateTime<Utc>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO autocrypt (addr, keydata, mutual, last_seen) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(addr) DO UPDATE SET keydata = ?2, mutual = ?3, last_seen = ?4
             WHERE ?4 >= last_seen",
            params![
                announced.addr,
                announced.keydata,
                announced.mutual,
                date.timestamp()
            ],
        )?;
        Ok(())
    }
}
