// SPDX-License-Identifier: GPL-3.0-only

//! Local SQLite cache of accounts, folders, message headers and bodies.

mod accounts;
mod bodies;
mod contacts;
mod flags;
mod folders;
mod lists;
mod offline;
mod outbox;
mod rules;
mod schema;
mod search;
mod senders;
mod snooze;
mod store;

use schema::MIGRATIONS;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::config::AccountConfig;
use crate::error::{Error, Result};
use crate::models::*;

/// The current time in SQL, as an integer (the dates' type).
const NOW: &str = "CAST(strftime('%s', 'now') AS INTEGER)";

/// A message in the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub id: i64,
    pub account: AccountId,
    /// When it is to be sent (scheduled, or when it was first tried).
    pub send_at: DateTime<Utc>,
    /// The next attempt, after a failure.
    pub next_try: DateTime<Utc>,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub message: crate::models::Outgoing,
}

/// Colours offered for accounts; new ones take the next in turn.
pub const ACCOUNT_COLORS: &[[u8; 3]] = &[
    [0x4c, 0x9a, 0xff],
    [0xf5, 0x8a, 0x3c],
    [0x3c, 0xb3, 0x71],
    [0xc0, 0x6c, 0xd8],
    [0xe0, 0x5a, 0x6b],
    [0x2a, 0xb3, 0xc0],
];

/// Header data for a message as it arrives from the server.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub uid: u32,
    pub message_id: Option<String>,
    /// Message-ID of the conversation's first message (see `parse::headers`).
    pub thread_key: Option<String>,
    /// Normalized Message-IDs from References and In-Reply-To.
    pub references: Vec<String>,
    pub subject: String,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub date: DateTime<Utc>,
    pub unread: bool,
    pub flagged: bool,
    /// Replied to (`\Answered`).
    pub answered: bool,
    /// Likely has attachments (a `multipart/mixed` message); corrected
    /// when the body is downloaded.
    pub has_attachments: bool,
    /// Gmail labels (user labels only).
    pub labels: Vec<String>,
}

/// A message's IMAP flags as the cache keeps them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Flags {
    pub unread: bool,
    pub flagged: bool,
    pub answered: bool,
    /// Gmail labels; `None` on other servers (left unchanged).
    pub labels: Option<Vec<String>>,
}

/// A folder's server state, as reported by STATUS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderState {
    pub uid_next: Option<u32>,
    pub modseq: Option<u64>,
    pub messages: Option<u32>,
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            // Cached mail is private: only the owner may read the folder.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    /// Another connection to the same database that can only read. None
    /// for one in memory, which a second connection would not see.
    pub fn reader(&self) -> Option<Self> {
        let path = self.conn.path().filter(|p| !p.is_empty())?;
        match Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => Some(Self { conn }),
            Err(e) => {
                tracing::warn!("no second connection to the mail cache: {e}");
                None
            }
        }
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        // Migration 7 added has_attachments; fill it from cached bodies.
        let fill_attachments = version > 0 && version < 7;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            conn.execute_batch(&format!(
                "BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;",
                i + 1
            ))?;
        }
        let db = Self { conn };
        db.name_keyring_entries(version == 0)?;
        db.backfill_contacts()?;
        db.backfill_text_index()?;
        db.remake_previews()?;
        db.retext_markup_bodies()?;
        db.regroup_conversations()?;
        if fill_attachments {
            db.backfill_attachments()?;
        }
        Ok(db)
    }

    /// Gives the database its keyring name once. A new database gets a
    /// random one, so that two installs side by side (the Flatpak and a
    /// package, say), which both number their accounts from 1, never
    /// share a password. One from before keeps the plain names its
    /// passwords are already saved under.
    fn name_keyring_entries(&self, new: bool) -> Result<()> {
        let name = if new { random_name() } else { String::new() };
        self.conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('keyring', ?1)",
            [name],
        )?;
        Ok(())
    }

    /// The name that sets this database's passwords apart in the keyring;
    /// empty for one made before there were names.
    pub fn keyring_name(&self) -> Result<String> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'keyring'", [], |r| {
                r.get(0)
            })?)
    }

    /// Fills the contacts table from cached mail the first time it is empty.
    fn backfill_contacts(&self) -> Result<()> {
        let empty: bool =
            self.conn
                .query_row("SELECT NOT EXISTS (SELECT 1 FROM contacts)", [], |r| {
                    r.get(0)
                })?;
        let has_mail: bool =
            self.conn
                .query_row("SELECT EXISTS (SELECT 1 FROM messages)", [], |r| r.get(0))?;
        if !empty || !has_mail {
            return Ok(());
        }
        let rows: Vec<(String, String, String, i64, bool)> = self
            .conn
            .prepare(
                "SELECT m.from_addr, m.to_addr, m.cc_addr, m.date, COALESCE(f.role, '') = 'sent'
                 FROM messages m JOIN folders f ON f.id = m.folder_id",
            )?
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (from, to, cc, date, sent) in rows {
            let from: Address = serde_json::from_str(&from).unwrap_or(Address {
                name: None,
                email: String::new(),
            });
            let to: Vec<Address> = serde_json::from_str(&to).unwrap_or_default();
            let cc: Vec<Address> = serde_json::from_str(&cc).unwrap_or_default();
            note_contacts(&self.conn, &from, &to, &cc, date, sent)?;
        }
        Ok(())
    }

    /// Marks cached messages whose downloaded bodies have attachments.
    fn backfill_attachments(&self) -> Result<()> {
        let rows: Vec<(i64, Vec<u8>)> = self
            .conn
            .prepare("SELECT message_id, raw FROM bodies")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, raw) in rows {
            let has = !crate::parse::body(id, &raw).attachments.is_empty();
            self.set_has_attachments(id, has)?;
        }
        Ok(())
    }

    /// Files the mail already here into conversations again, once for each
    /// change in how they are formed: oldest first, as it arrived.
    fn regroup_conversations(&self) -> Result<()> {
        const MADE: &str = "subjects";
        let done: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'conversations' AND value = ?1)",
            [MADE],
            |r| r.get(0),
        )?;
        if done {
            return Ok(());
        }
        type Row = (i64, AccountId, Option<String>, String);
        let messages: Vec<Row> = self
            .conn
            .prepare(
                "SELECT m.id, f.account_id, m.message_id, m.subject
                   FROM messages m JOIN folders f ON f.id = m.folder_id
                  ORDER BY m.date, m.id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE messages SET thread_key = NULL", [])?;
        {
            let mut refs =
                tx.prepare("SELECT ref FROM refs WHERE message_id = ?1 ORDER BY rowid")?;
            let mut store = tx.prepare("UPDATE messages SET thread_key = ?2 WHERE id = ?1")?;
            for (id, account, message_id, subject) in messages {
                let references: Vec<String> = refs
                    .query_map([id], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                // As `parse::headers` gives it: the first reference, else
                // the message itself.
                let key = references.first().cloned().or_else(|| {
                    message_id
                        .as_deref()
                        .map(crate::parse::normalize_id)
                        .filter(|id| !id.is_empty())
                });
                let threading = Threading {
                    message_id: message_id.as_deref(),
                    references: &references,
                    subject: &subject,
                    key,
                };
                store.execute(params![id, resolve_thread(&tx, account, &threading)?])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('conversations', ?1)",
            [MADE],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Makes the previews of mail already here again, once for each change
    /// in how they are made.
    fn remake_previews(&self) -> Result<()> {
        const MADE: &str = "2";
        let done: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'previews' AND value = ?1)",
            [MADE],
            |r| r.get(0),
        )?;
        if done {
            return Ok(());
        }
        let ids: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM messages WHERE preview <> ''")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let tx = self.conn.unchecked_transaction()?;
        {
            // One at a time: all the texts together may be large.
            let mut text = tx.prepare("SELECT body FROM message_text WHERE rowid = ?1")?;
            let mut store = tx.prepare("UPDATE messages SET preview = ?2 WHERE id = ?1")?;
            for id in ids {
                let body: Option<String> = text.query_row([id], |r| r.get(0)).optional()?;
                if let Some(body) = body {
                    store.execute(params![id, crate::preview::preview(&body)])?;
                }
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('previews', ?1)",
            [MADE],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Takes the text of mail already here again, once, where it was taken
    /// from a plain part that is markup (see [`crate::parse::body`]): its
    /// search text and preview showed the sender's style sheet.
    fn retext_markup_bodies(&self) -> Result<()> {
        const MADE: &str = "1";
        let done: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'markup-text' AND value = ?1)",
            [MADE],
            |r| r.get(0),
        )?;
        if done {
            return Ok(());
        }
        let ids: Vec<i64> = self
            .conn
            .prepare(
                "SELECT rowid FROM message_text WHERE ltrim(body, ' ' || char(9, 10, 13)) LIKE '<!--%'
                 OR ltrim(body, ' ' || char(9, 10, 13)) LIKE '<style%'
                 OR ltrim(body, ' ' || char(9, 10, 13)) LIKE '<html%'
                 OR ltrim(body, ' ' || char(9, 10, 13)) LIKE '<head%'
                 OR ltrim(body, ' ' || char(9, 10, 13)) LIKE '<!doctype%'",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let tx = self.conn.unchecked_transaction()?;
        {
            // One at a time: the messages together may be large.
            let mut raw = tx.prepare("SELECT raw FROM bodies WHERE message_id = ?1")?;
            let mut text =
                tx.prepare("INSERT OR REPLACE INTO message_text (rowid, body) VALUES (?1, ?2)")?;
            let mut preview = tx.prepare("UPDATE messages SET preview = ?2 WHERE id = ?1")?;
            for id in ids {
                let Some(bytes) = raw.query_row([id], |r| r.get::<_, Vec<u8>>(0)).optional()?
                else {
                    continue;
                };
                let body = crate::parse::body(id, &bytes).text;
                text.execute(params![id, body])?;
                preview.execute(params![id, crate::preview::preview(&body)])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('markup-text', ?1)",
            [MADE],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Indexes the text of already downloaded bodies, once.
    fn backfill_text_index(&self) -> Result<()> {
        let missing: Vec<(i64, Vec<u8>)> = self
            .conn
            .prepare("SELECT message_id, raw FROM bodies WHERE message_id NOT IN (SELECT rowid FROM message_text)")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, raw) in missing {
            let text = crate::parse::body(id, &raw).text;
            self.conn.execute(
                "INSERT OR REPLACE INTO message_text (rowid, body) VALUES (?1, ?2)",
                params![id, text],
            )?;
        }
        Ok(())
    }
}

fn folder_from_row(r: &Row<'_>) -> rusqlite::Result<Folder> {
    let role: Option<String> = r.get(4)?;
    Ok(Folder {
        id: r.get(0)?,
        account_id: r.get(1)?,
        path: r.get(2)?,
        name: r.get(3)?,
        role: role.as_deref().and_then(FolderRole::parse),
        unread: r.get(5)?,
        color: r.get::<_, Option<i64>>(6)?.map(|c| {
            let [_, _, _, _, _, r, g, b] = c.to_be_bytes();
            [r, g, b]
        }),
        offline: crate::models::Offline {
            keep: crate::models::Keep::from_sql(r.get::<_, Option<String>>(7)?.as_deref()),
            bodies: r.get(8)?,
        },
        favourite: r.get(9)?,
    })
}

/// Records the people on a message. Recipients of mail you sent count
/// most; automated senders are never suggested.
fn note_contacts(
    conn: &rusqlite::Connection,
    from: &Address,
    to: &[Address],
    cc: &[Address],
    date: i64,
    sent: bool,
) -> Result<()> {
    let mut upsert = conn.prepare_cached(
        "INSERT INTO contacts (email, name, score, last_seen) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (email) DO UPDATE SET
           score = score + excluded.score,
           last_seen = max(last_seen, excluded.last_seen),
           name = COALESCE(excluded.name, name)",
    )?;
    let people: Vec<(&Address, i64)> = if sent {
        to.iter().chain(cc).map(|a| (a, 3)).collect()
    } else {
        std::iter::once((from, 1))
            .chain(cc.iter().map(|a| (a, 1)))
            .collect()
    };
    for (a, weight) in people {
        let email = a.email.trim().to_lowercase();
        if email.is_empty() || !email.contains('@') || is_automated(&email) {
            continue;
        }
        let name = a
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.contains('@'));
        upsert.execute(params![email, name, weight, date])?;
    }
    Ok(())
}

fn is_automated(email: &str) -> bool {
    let local = email.split('@').next().unwrap_or("");
    [
        "noreply",
        "no-reply",
        "no_reply",
        "donotreply",
        "do-not-reply",
        "notification",
        "notifications",
        "mailer-daemon",
        "bounce",
        "postmaster",
    ]
    .iter()
    .any(|p| local.contains(p))
}

/// The thread keys and subjects of the account's messages that are one of
/// `n` message ids, are in one of those threads, or refer to one of them.
/// The indexed
/// lookups come first: filtering by account first made SQLite go through
/// every message of the account, about 10 ms a message on a mailbox of
/// 20,000, for each new message while the window waited on the database.
fn thread_lookup(n: usize) -> String {
    let list = vec!["?"; n].join(",");
    format!(
        "SELECT DISTINCT m.thread_key, m.subject FROM messages m
         WHERE m.thread_key IS NOT NULL
           AND m.folder_id IN (SELECT id FROM folders WHERE account_id = ?)
           AND m.id IN (
                 SELECT id FROM messages WHERE lower(message_id) IN ({list})
           UNION SELECT id FROM messages WHERE thread_key IN ({list})
           UNION SELECT message_id FROM refs WHERE ref IN ({list}))"
    )
}

/// What a message is filed into a conversation by.
pub(crate) struct Threading<'a> {
    pub message_id: Option<&'a str>,
    /// Normalized Message-IDs from References and In-Reply-To.
    pub references: &'a [String],
    pub subject: &'a str,
    /// Its key when no message linked to it is here yet.
    pub key: Option<String>,
}

/// Picks the conversation for a new message: any conversation it references,
/// that references it, or that shares a reference with it, as long as the
/// subjects match (as Gmail does: a bot that answers its last report with
/// a new one starts a conversation each time). When it links several, they
/// are merged into one.
fn resolve_thread(
    tx: &rusqlite::Transaction<'_>,
    account: AccountId,
    m: &Threading<'_>,
) -> Result<Option<String>> {
    let own = m
        .message_id
        .map(crate::parse::normalize_id)
        .filter(|id| !id.is_empty());
    let mut ids: Vec<String> = m.references.to_vec();
    ids.extend(own.clone());
    if ids.is_empty() {
        return Ok(m.key.clone());
    }
    let sql = thread_lookup(ids.len());
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&account];
    for _ in 0..3 {
        args.extend(ids.iter().map(|i| i as &dyn rusqlite::ToSql));
    }
    let linked: Vec<(String, String)> = tx
        .prepare(&sql)?
        .query_map(args.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mine = crate::parse::base_subject(m.subject);
    let same = |subject: &str| {
        let theirs = crate::parse::base_subject(subject);
        mine.is_empty() || theirs.is_empty() || theirs == mine
    };
    let mut keys: Vec<String> = linked
        .iter()
        .filter(|(_, subject)| same(subject))
        .map(|(key, _)| key.clone())
        .collect();
    keys.sort();
    keys.dedup();
    let Some(chosen) = keys.first().cloned() else {
        if linked.is_empty() {
            return Ok(m.key.clone());
        }
        // Linked only to other subjects: a conversation of its own, under
        // a key none of theirs can be (a reply that arrived first takes
        // this message's id as its key).
        return Ok(own.map(|id| format!("{id}#")).or_else(|| m.key.clone()));
    };
    for other in &keys[1..] {
        tx.execute(
            "UPDATE messages SET thread_key = ?1 WHERE thread_key = ?2
               AND folder_id IN (SELECT id FROM folders WHERE account_id = ?3)",
            params![chosen, other, account],
        )?;
    }
    Ok(Some(chosen))
}

const SUMMARY_COLUMNS: &str =
    "m.id, f.account_id, m.folder_id, m.uid, m.from_addr, m.to_addr, m.cc_addr,
     m.subject, m.preview, m.date, m.unread, m.flagged, m.message_id, m.thread_key,
     m.answered, m.has_attachments, m.labels";

/// Reads [`SUMMARY_COLUMNS`] followed by thread size and "any unread".
fn summary_from_row(r: &Row<'_>) -> rusqlite::Result<MessageSummary> {
    let json = |i: usize| -> rusqlite::Result<String> { r.get(i) };
    let date: i64 = r.get(9)?;
    Ok(MessageSummary {
        id: r.get(0)?,
        account_id: r.get(1)?,
        folder_id: r.get(2)?,
        uid: r.get(3)?,
        from: serde_json::from_str(&json(4)?).unwrap_or(Address {
            name: None,
            email: String::new(),
        }),
        to: serde_json::from_str(&json(5)?).unwrap_or_default(),
        cc: serde_json::from_str(&json(6)?).unwrap_or_default(),
        subject: r.get(7)?,
        preview: r.get(8)?,
        date: Utc.timestamp_opt(date, 0).single().unwrap_or_default(),
        unread: r.get::<_, bool>(10)? || r.get::<_, bool>(18)?,
        flagged: r.get(11)?,
        message_id: r.get(12)?,
        thread_key: r.get(13)?,
        answered: r.get(14)?,
        has_attachments: r.get(15)?,
        labels: serde_json::from_str(&json(16)?).unwrap_or_default(),
        thread_count: r.get(17)?,
    })
}

fn to_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("model types always serialize")
}

fn from_json<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_str(s)
        .map_err(|e| Error::Db(rusqlite::Error::ToSqlConversionFailure(e.into())))
}

fn pack_color([r, g, b]: [u8; 3]) -> i64 {
    (i64::from(r) << 16) | (i64::from(g) << 8) | i64::from(b)
}

fn unpack_color(c: i64) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

/// Sixteen random hex digits.
fn random_name() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 8];
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        // Not worth failing over: the time is unique enough per computer.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        bytes = (now.as_nanos() as u64).to_be_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests;
