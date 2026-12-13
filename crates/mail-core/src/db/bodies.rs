// SPDX-License-Identifier: GPL-3.0-only

//! Message bodies and Autocrypt keys.

use super::*;

impl Db {
    /// The key last announced for `addr` with Autocrypt, if any.
    pub fn autocrypt_key(&self, addr: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT keydata FROM autocrypt WHERE addr = ?1",
                params![addr.trim().to_ascii_lowercase()],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn store_body(&self, id: MessageId, raw: &[u8], preview: &str, text: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO message_text (rowid, body) VALUES (?1, ?2)",
            params![id, text],
        )?;
        self.conn.execute(
            "INSERT OR REPLACE INTO bodies (message_id, raw) VALUES (?1, ?2)",
            params![id, raw],
        )?;
        self.conn.execute(
            "UPDATE messages SET preview = ?2 WHERE id = ?1",
            params![id, preview],
        )?;
        Ok(())
    }

    pub fn raw_body(&self, id: MessageId) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row("SELECT raw FROM bodies WHERE message_id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }
}
