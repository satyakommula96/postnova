// SPDX-License-Identifier: GPL-3.0-only

//! Blocked senders.

use super::*;

impl Db {
    /// Blocks a sender: `pattern` is an address or `@domain`.
    pub fn block_sender(&self, pattern: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO blocked_senders (pattern) VALUES (?1)",
            params![pattern.trim().to_ascii_lowercase()],
        )?;
        Ok(())
    }

    pub fn unblock_sender(&self, pattern: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM blocked_senders WHERE pattern = ?1",
            params![pattern.trim().to_ascii_lowercase()],
        )?;
        Ok(())
    }

    /// Blocked addresses and `@domain`s, sorted.
    pub fn blocked_senders(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT pattern FROM blocked_senders ORDER BY pattern")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
