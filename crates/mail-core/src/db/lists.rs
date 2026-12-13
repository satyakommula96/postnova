// SPDX-License-Identifier: GPL-3.0-only

//! Message lists and conversations shown in folders.

use super::*;

impl Db {
    pub fn messages(&self, folder_id: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        self.query_messages("WHERE m.folder_id = ?1", folder_id, limit)
    }

    /// Inbox messages from every account, newest first.
    pub fn unified_inbox(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.query_messages("WHERE f.role = 'inbox' AND ?1 = ?1", 0, limit)
    }

    pub fn message(&self, id: MessageId) -> Result<MessageSummary> {
        self.query_messages("WHERE m.id = ?1", id, 1)?
            .pop()
            .ok_or(Error::NotFound("message"))
    }

    pub(super) fn query_messages(
        &self,
        filter: &str,
        arg: i64,
        limit: usize,
    ) -> Result<Vec<MessageSummary>> {
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS}, 1, m.unread
             FROM messages m JOIN folders f ON f.id = m.folder_id
             {filter} ORDER BY m.date DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![arg, limit as i64], summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One entry per conversation in a folder: its newest message there,
    /// how many messages the conversation has across the account (sent
    /// replies included, Trash and Junk not), and unread if any is.
    pub fn threads(&self, folder_id: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        self.query_threads("m.folder_id = ?1", folder_id, limit)
    }

    /// Conversations in every inbox.
    pub fn unified_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.role_threads(FolderRole::Inbox, limit)
    }

    /// Conversations in the folders with `role`, across all accounts.
    pub fn role_threads(&self, role: FolderRole, limit: usize) -> Result<Vec<MessageSummary>> {
        let filter = format!("f.role = '{}' AND ?1 = ?1", role.as_str());
        self.query_threads(&filter, 0, limit)
    }

    /// Flagged conversations across all accounts (not in Trash or Junk).
    pub fn starred_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.query_threads(
            "m.flagged AND COALESCE(f.role, '') NOT IN ('trash', 'junk') AND ?1 = ?1",
            0,
            limit,
        )
    }

    /// How many distinct flagged messages there are (not in Trash or Junk).
    pub fn starred_count(&self) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(DISTINCT f.account_id || ':' || COALESCE(lower(m.message_id), m.id))
             FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.flagged AND COALESCE(f.role, '') NOT IN ('trash', 'junk')",
            [],
            |r| r.get(0),
        )?)
    }

    fn query_threads(&self, filter: &str, arg: i64, limit: usize) -> Result<Vec<MessageSummary>> {
        let sql = format!(
            "WITH scoped AS (
                 SELECT m.id, f.account_id, m.date, m.unread,
                        COALESCE(m.thread_key, 'id:' || m.id) AS tk
                 FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE {filter}
             ),
             heads AS (
                 SELECT id, tk,
                        ROW_NUMBER() OVER (PARTITION BY account_id, tk ORDER BY date DESC) AS rn,
                        MAX(unread) OVER (PARTITION BY account_id, tk) AS any_unread
                 FROM scoped
             )
             SELECT {SUMMARY_COLUMNS},
                    MAX(1, (SELECT COUNT(DISTINCT COALESCE(m2.message_id, m2.id))
                            FROM messages m2 JOIN folders f2 ON f2.id = m2.folder_id
                            WHERE f2.account_id = f.account_id AND m2.thread_key = m.thread_key
                              AND COALESCE(f2.role, '') NOT IN ('trash', 'junk'))),
                    h.any_unread
             FROM heads h JOIN messages m ON m.id = h.id JOIN folders f ON f.id = m.folder_id
             WHERE h.rn = 1
               -- A conversation is hidden while its newest message is
               -- snoozed (a new reply brings it back early).
               AND h.id NOT IN (SELECT message_id FROM snoozed WHERE until > {NOW})
             -- A message back from snoozing sorts as if it arrived then.
             ORDER BY COALESCE(
                 (SELECT s.until FROM snoozed s WHERE s.message_id = m.id AND s.until <= {NOW}),
                 m.date
             ) DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![arg, limit as i64], summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
