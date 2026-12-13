// SPDX-License-Identifier: GPL-3.0-only

//! Address suggestions and address books (CardDAV and the directory).

use super::*;

impl Db {
    /// Address suggestions for `query`: prefix matches first; among them
    /// people in an address book first, then those you write to most, then
    /// the most recent. Address-book names win over names seen in mail.
    pub fn contacts(&self, query: &str, limit: usize) -> Result<Vec<Address>> {
        let q = query.trim().to_lowercase();
        if q.len() < 2 {
            return Ok(vec![]);
        }
        let escaped = q
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let mut stmt = self.conn.prepare(
            "WITH people AS (
                 SELECT lower(email) AS email, name, 1 AS book, 0 AS score, 0 AS last_seen
                   FROM address_book
                 UNION ALL
                 SELECT lower(email), name, 0, score, last_seen FROM contacts
             ),
             matches AS (
                 SELECT email,
                        COALESCE(MAX(CASE WHEN book = 1 THEN name END), MAX(name)) AS name,
                        MAX(book) AS book, MAX(score) AS score, MAX(last_seen) AS last_seen
                   FROM people
                  WHERE email LIKE ?1 ESCAPE '\\' OR lower(COALESCE(name, '')) LIKE ?1 ESCAPE '\\'
                  GROUP BY email
             )
             SELECT name, email FROM matches
             ORDER BY (email LIKE ?2 ESCAPE '\\' OR lower(COALESCE(name, '')) LIKE ?2 ESCAPE '\\') DESC,
                      book DESC, score DESC, last_seen DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![format!("%{escaped}%"), format!("{escaped}%"), limit as i64],
            |r| {
                Ok(Address {
                    name: r.get(0)?,
                    email: r.get(1)?,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The saved sync token of an address book.
    pub fn book_token(&self, account: AccountId, book: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT token FROM address_book_sync WHERE account_id = ?1 AND book = ?2",
                params![account, book],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// The cached version (etag) of a card.
    pub fn card_etag(&self, account: AccountId, href: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT etag FROM address_book WHERE account_id = ?1 AND href = ?2 LIMIT 1",
                params![account, href],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Applies an address book's changes (see [`crate::carddav::Changes`])
    /// and saves its new token. `book` is the book's path.
    pub fn apply_book_changes(
        &mut self,
        account: AccountId,
        book: &str,
        changes: &crate::carddav::Changes,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let prefix = format!("{}/", book.trim_end_matches('/'));
        if changes.full {
            let keep: std::collections::HashSet<&str> = changes
                .cards
                .iter()
                .map(|c| c.href.as_str())
                .chain(changes.kept.iter().map(String::as_str))
                .collect();
            let cached: Vec<String> = tx
                .prepare("SELECT DISTINCT href FROM address_book WHERE account_id = ?1")?
                .query_map([account], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for href in cached {
                if href.starts_with(&prefix) && !keep.contains(href.as_str()) {
                    tx.execute(
                        "DELETE FROM address_book WHERE account_id = ?1 AND href = ?2",
                        params![account, href],
                    )?;
                }
            }
        }
        for href in &changes.removed {
            tx.execute(
                "DELETE FROM address_book WHERE account_id = ?1 AND href = ?2",
                params![account, href],
            )?;
        }
        for card in &changes.cards {
            tx.execute(
                "DELETE FROM address_book WHERE account_id = ?1 AND href = ?2",
                params![account, card.href],
            )?;
            for email in &card.emails {
                tx.execute(
                    "INSERT OR IGNORE INTO address_book (account_id, href, etag, name, email, photo)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![account, card.href, card.etag, card.name, email, card.photo],
                )?;
            }
        }
        tx.execute(
            "INSERT INTO address_book_sync (account_id, book, token) VALUES (?1, ?2, ?3)
             ON CONFLICT (account_id, book) DO UPDATE SET token = excluded.token",
            params![account, book, changes.token],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Every card in the address books, by name (people without one go by
    /// their address).
    pub fn book_contacts(&self) -> Result<Vec<crate::models::BookContact>> {
        let mut stmt = self.conn.prepare(
            "SELECT account_id, href, name, email,
                    photo IS NOT NULL
                    OR EXISTS (SELECT 1 FROM directory_photo d WHERE d.email = lower(address_book.email))
               FROM address_book
             ORDER BY account_id, href, rowid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, AccountId>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, bool>(4)?,
            ))
        })?;
        let mut cards: Vec<crate::models::BookContact> = Vec::new();
        let mut last: Option<(AccountId, String)> = None;
        for row in rows {
            let (account, href, name, email, photo) = row?;
            let key = Some((account, href));
            match cards.last_mut() {
                Some(card) if key == last => {
                    card.emails.push(email);
                    card.photo |= photo;
                }
                _ => cards.push(crate::models::BookContact {
                    account,
                    name,
                    emails: vec![email],
                    photo,
                }),
            }
            last = key;
        }
        cards.sort_by_cached_key(|c| c.display().to_lowercase());
        Ok(cards)
    }

    /// The photo on an address-book card with this address, if any.
    /// The photo for this address: on its address-book card, else from
    /// the organization's directory.
    pub fn contact_photo(&self, email: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT photo FROM (
                     SELECT photo, 0 AS rank FROM address_book
                      WHERE lower(email) = lower(?1) AND photo IS NOT NULL
                     UNION ALL
                     SELECT photo, 1 FROM directory_photo WHERE email = lower(?1)
                 ) ORDER BY rank LIMIT 1",
                [email],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The directory photos kept for the account: address → photo URL.
    pub fn directory_photo_urls(
        &self,
        account: AccountId,
    ) -> Result<std::collections::HashMap<String, String>> {
        Ok(self
            .conn
            .prepare("SELECT email, url FROM directory_photo WHERE account_id = ?1")?
            .query_map([account], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps the account's directory photos: `fresh` (address, URL, photo)
    /// are saved, and only the addresses in `keep` stay.
    pub fn apply_directory_photos(
        &mut self,
        account: AccountId,
        fresh: &[(String, String, Vec<u8>)],
        keep: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let saved: Vec<String> = tx
            .prepare("SELECT email FROM directory_photo WHERE account_id = ?1")?
            .query_map([account], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for email in saved.iter().filter(|e| !keep.contains(*e)) {
            tx.execute(
                "DELETE FROM directory_photo WHERE account_id = ?1 AND email = ?2",
                params![account, email],
            )?;
        }
        for (email, url, photo) in fresh {
            tx.execute(
                "INSERT INTO directory_photo (account_id, email, url, photo) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (account_id, email) DO UPDATE SET url = excluded.url, photo = excluded.photo",
                params![account, email, url, photo],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Forgets address books the server no longer has.
    pub fn retain_books(&mut self, account: AccountId, books: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        let saved: Vec<String> = tx
            .prepare("SELECT book FROM address_book_sync WHERE account_id = ?1")?
            .query_map([account], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for book in saved.iter().filter(|b| !books.contains(b)) {
            let prefix = format!("{}/%", book.trim_end_matches('/'));
            tx.execute(
                "DELETE FROM address_book WHERE account_id = ?1 AND href LIKE ?2",
                params![account, prefix],
            )?;
            tx.execute(
                "DELETE FROM address_book_sync WHERE account_id = ?1 AND book = ?2",
                params![account, book],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
