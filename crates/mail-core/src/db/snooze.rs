// SPDX-License-Identifier: GPL-3.0-only

//! Snoozed messages.

use super::*;

impl Db {
    /// Hides a message until `until` (see the `snoozed` table).
    pub fn snooze(&self, id: MessageId, until: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO snoozed (message_id, until, notified) VALUES (?1, ?2, 0)
             ON CONFLICT(message_id) DO UPDATE SET until = ?2, notified = 0",
            params![id, until.timestamp()],
        )?;
        Ok(())
    }

    pub fn unsnooze(&self, id: MessageId) -> Result<()> {
        self.conn
            .execute("DELETE FROM snoozed WHERE message_id = ?1", params![id])?;
        Ok(())
    }

    /// Messages snoozed and not yet back, soonest back first.
    pub fn snoozed(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        let mut list = self.query_messages(
            &format!(
                "WHERE m.id IN (SELECT message_id FROM snoozed WHERE until > {NOW}) AND ?1 = ?1"
            ),
            0,
            limit,
        )?;
        let until = |m: &MessageSummary| self.snoozed_until(m.id).ok().flatten();
        list.sort_by_key(|m| until(m));
        Ok(list)
    }

    /// When a snoozed message comes back, if it is snoozed.
    pub fn snoozed_until(&self, id: MessageId) -> Result<Option<DateTime<Utc>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT until FROM snoozed WHERE message_id = ?1",
                params![id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .and_then(|s| DateTime::from_timestamp(s, 0)))
    }

    pub fn snoozed_count(&self) -> Result<u32> {
        Ok(self.conn.query_row(
            &format!("SELECT COUNT(*) FROM snoozed WHERE until > {NOW}"),
            [],
            |r| r.get(0),
        )?)
    }

    /// Whether [`Self::take_returned`] has anything to announce.
    pub fn any_returned(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM snoozed WHERE until <= {NOW} AND notified = 0)"),
            [],
            |r| r.get(0),
        )?)
    }

    /// Snoozed messages that are back and not yet announced; they are
    /// marked announced.
    pub fn take_returned(&self) -> Result<Vec<MessageSummary>> {
        let back = self.query_messages(
            &format!(
                "WHERE m.id IN (SELECT message_id FROM snoozed WHERE until <= {NOW} AND notified = 0)
                   AND ?1 = ?1"
            ),
            0,
            usize::MAX >> 1,
        )?;
        for m in &back {
            self.conn.execute(
                "UPDATE snoozed SET notified = 1 WHERE message_id = ?1",
                params![m.id],
            )?;
        }
        Ok(back)
    }
}
