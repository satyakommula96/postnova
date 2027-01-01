// SPDX-License-Identifier: GPL-3.0-only

//! Rules for new mail, and which mail they have been through.

use super::*;
use crate::models::{Rule, RuleField, RuleId};

impl Db {
    /// Every account's rules, in the order they apply.
    pub fn rules(&self) -> Result<Vec<Rule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, field, text, moves, folder_id, mark_read, star
             FROM rules ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Rule {
                id: r.get(0)?,
                account_id: r.get(1)?,
                field: RuleField::from_db(&r.get::<_, String>(2)?),
                text: r.get(3)?,
                moves: r.get(4)?,
                folder: r.get(5)?,
                mark_read: r.get(6)?,
                star: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Adds a rule (`id` 0) or changes the one with its id.
    pub fn save_rule(&self, rule: &Rule) -> Result<()> {
        self.conn.execute(
            "INSERT INTO rules (id, account_id, field, text, moves, folder_id, mark_read, star)
             VALUES (NULLIF(?1, 0), ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (id) DO UPDATE SET account_id = ?2, field = ?3, text = ?4,
                 moves = ?5, folder_id = ?6, mark_read = ?7, star = ?8",
            params![
                rule.id,
                rule.account_id,
                rule.field.as_str(),
                rule.text.trim(),
                rule.moves,
                rule.folder,
                rule.mark_read,
                rule.star
            ],
        )?;
        Ok(())
    }

    pub fn delete_rule(&self, id: RuleId) -> Result<()> {
        self.conn.execute("DELETE FROM rules WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The folder's messages that came since this was last asked; each is
    /// given once. The first time, and after the server numbered the
    /// folder anew, none are: what is there is old mail.
    pub fn take_unsorted(&self, folder: FolderId) -> Result<Vec<MessageSummary>> {
        let Some(validity) = self.uid_validity(folder)? else {
            return Ok(Vec::new());
        };
        let before: Option<u32> = self
            .conn
            .query_row(
                "SELECT uid FROM rule_progress WHERE folder_id = ?1 AND uid_validity = ?2",
                params![folder, validity],
                |r| r.get(0),
            )
            .optional()?;
        let last: u32 = self.conn.query_row(
            "SELECT COALESCE(MAX(uid), 0) FROM messages WHERE folder_id = ?1",
            [folder],
            |r| r.get(0),
        )?;
        // Never back: the newest message may have been deleted.
        let last = last.max(before.unwrap_or(0));
        if before != Some(last) {
            self.conn.execute(
                "INSERT OR REPLACE INTO rule_progress (folder_id, uid_validity, uid)
                 VALUES (?1, ?2, ?3)",
                params![folder, validity, last],
            )?;
        }
        match before {
            Some(before) if last > before => self.query_messages(
                &format!("WHERE m.folder_id = ?1 AND m.uid > {before}"),
                folder,
                i64::MAX as usize,
            ),
            _ => Ok(Vec::new()),
        }
    }

    /// Notes that a message (by its Message-ID) has been sorted, by a rule
    /// or by the user: rules leave it where it is from now on.
    pub fn mark_sorted(&self, account: AccountId, message_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO sorted (account_id, message_id) VALUES (?1, ?2)",
            params![account, message_id],
        )?;
        Ok(())
    }

    pub fn is_sorted(&self, account: AccountId, message_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sorted WHERE account_id = ?1 AND message_id = ?2)",
            params![account, message_id],
            |r| r.get(0),
        )?)
    }

    /// Accounts whose server ran Postnova's whole filter when last asked.
    pub fn server_filters(&self) -> Result<Vec<AccountId>> {
        let mut stmt = self.conn.prepare("SELECT account_id FROM server_filters")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_server_filter(&self, account: AccountId, active: bool) -> Result<()> {
        self.conn.execute(
            if active {
                "INSERT OR IGNORE INTO server_filters (account_id)
                 SELECT id FROM accounts WHERE id = ?1"
            } else {
                "DELETE FROM server_filters WHERE account_id = ?1"
            },
            [account],
        )?;
        Ok(())
    }
}
