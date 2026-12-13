// SPDX-License-Identifier: GPL-3.0-only

//! Accounts.

use super::*;

impl Db {
    pub fn insert_account(&self, config: &AccountConfig) -> Result<Account> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))?;
        let color = ACCOUNT_COLORS[count as usize % ACCOUNT_COLORS.len()];
        self.conn.execute(
            "INSERT INTO accounts (config, color) VALUES (?1, ?2)",
            params![to_json(config), pack_color(color)],
        )?;
        Ok(Account {
            id: self.conn.last_insert_rowid(),
            config: config.clone(),
            color,
        })
    }

    pub fn set_account_color(&self, id: AccountId, color: [u8; 3]) -> Result<()> {
        self.conn.execute(
            "UPDATE accounts SET color = ?2 WHERE id = ?1",
            params![id, pack_color(color)],
        )?;
        Ok(())
    }

    pub fn update_account_config(&self, id: AccountId, config: &AccountConfig) -> Result<()> {
        self.conn.execute(
            "UPDATE accounts SET config = ?2 WHERE id = ?1",
            params![id, to_json(config)],
        )?;
        Ok(())
    }

    pub fn delete_account(&self, id: AccountId) -> Result<()> {
        self.conn
            .execute("DELETE FROM accounts WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, config, color FROM accounts ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            let config: String = r.get(1)?;
            Ok((r.get::<_, i64>(0)?, config, r.get::<_, i64>(2)?))
        })?;
        rows.map(|row| {
            let (id, config, color) = row?;
            Ok(Account {
                id,
                config: from_json(&config)?,
                color: unpack_color(color),
            })
        })
        .collect()
    }

    pub fn account(&self, id: AccountId) -> Result<Account> {
        self.accounts()?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or(Error::NotFound("account"))
    }
}
