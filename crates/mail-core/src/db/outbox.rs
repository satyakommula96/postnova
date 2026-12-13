// SPDX-License-Identifier: GPL-3.0-only

//! The outbox queue.

use super::*;

impl Db {
    /// Messages matching every word of `query`, newest first, one copy
    /// each. Words match sender, recipients, subject or preview; `from:`,
    /// `to:` and `subject:` narrow a word to one field.
    /// Keeps `out` to send from `account` at `send_at`.
    pub fn queue(
        &self,
        account: AccountId,
        out: &crate::models::Outgoing,
        send_at: DateTime<Utc>,
    ) -> Result<i64> {
        let message =
            serde_json::to_string(out).map_err(|e| crate::error::Error::Message(e.to_string()))?;
        self.conn.execute(
            "INSERT INTO outbox (account_id, send_at, next_try, message) VALUES (?1, ?2, ?2, ?3)",
            params![account, send_at.timestamp(), message],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Everything waiting to be sent, soonest first.
    pub fn outbox(&self) -> Result<Vec<Queued>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, send_at, next_try, attempts, last_error, message
             FROM outbox ORDER BY send_at, id",
        )?;
        let rows = stmt.query_map([], |r| {
            let message: String = r.get(6)?;
            Ok(Queued {
                id: r.get(0)?,
                account: r.get(1)?,
                send_at: DateTime::from_timestamp(r.get(2)?, 0).unwrap_or_default(),
                next_try: DateTime::from_timestamp(r.get(3)?, 0).unwrap_or_default(),
                attempts: r.get(4)?,
                last_error: r.get(5)?,
                message: serde_json::from_str(&message).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn unqueue(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM outbox WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Notes a failed attempt; the next one is at `next_try`.
    pub fn queue_failed(&self, id: i64, error: &str, next_try: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET attempts = attempts + 1, last_error = ?2, next_try = ?3 WHERE id = ?1",
            params![id, error, next_try.timestamp()],
        )?;
        Ok(())
    }

    /// Sends a queued message at the next chance.
    pub fn queue_now(&self, id: i64) -> Result<()> {
        let now = Utc::now().timestamp();
        self.conn.execute(
            "UPDATE outbox SET send_at = MIN(send_at, ?2), next_try = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        Ok(())
    }
}
