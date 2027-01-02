// SPDX-License-Identifier: GPL-3.0-only

//! The database schema, as the migrations that build it.

/// The schema, one change after another; a database runs those it has
/// not run yet.
pub(super) const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE accounts (
    id      INTEGER PRIMARY KEY,
    config  TEXT NOT NULL,
    color   INTEGER NOT NULL
);
CREATE TABLE folders (
    id           INTEGER PRIMARY KEY,
    account_id   INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    path         TEXT NOT NULL,
    name         TEXT NOT NULL,
    role         TEXT,
    uid_validity INTEGER,
    UNIQUE (account_id, path)
);
CREATE TABLE messages (
    id          INTEGER PRIMARY KEY,
    folder_id   INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uid         INTEGER NOT NULL,
    message_id  TEXT,
    subject     TEXT NOT NULL,
    from_addr   TEXT NOT NULL,
    to_addr     TEXT NOT NULL,
    cc_addr     TEXT NOT NULL,
    date        INTEGER NOT NULL,
    unread      INTEGER NOT NULL,
    flagged     INTEGER NOT NULL,
    preview     TEXT NOT NULL DEFAULT '',
    UNIQUE (folder_id, uid)
);
CREATE INDEX messages_by_date ON messages (folder_id, date DESC);
CREATE TABLE bodies (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    raw        BLOB NOT NULL
);
"#,
    r#"
-- What the server reported at the last complete sync, to skip unchanged folders.
ALTER TABLE folders ADD COLUMN uid_next INTEGER;
ALTER TABLE folders ADD COLUMN modseq INTEGER;
ALTER TABLE folders ADD COLUMN message_count INTEGER;
"#,
    r#"
-- Conversations. Cached headers lack the threading fields, so the cache is
-- emptied once and refilled by the next sync.
ALTER TABLE messages ADD COLUMN thread_key TEXT;
CREATE INDEX messages_by_thread ON messages (thread_key);
DELETE FROM messages;
UPDATE folders SET uid_validity = NULL, uid_next = NULL, modseq = NULL, message_count = NULL;
"#,
    r#"
-- Every Message-ID a message references, so conversations can be joined
-- whichever order their messages arrive in. Cache refilled once more.
CREATE TABLE refs (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    ref        TEXT NOT NULL
);
CREATE INDEX refs_by_ref ON refs (ref);
CREATE INDEX messages_by_lower_id ON messages (lower(message_id));
DELETE FROM messages;
UPDATE folders SET uid_validity = NULL, uid_next = NULL, modseq = NULL, message_count = NULL;
"#,
    r#"
-- People seen in mail, for address autocomplete. Filled as mail arrives;
-- existing mail is backfilled once by Db::open.
CREATE TABLE contacts (
    email     TEXT PRIMARY KEY,
    name      TEXT,
    score     INTEGER NOT NULL DEFAULT 0,
    last_seen INTEGER NOT NULL DEFAULT 0
);
"#,
    r#"
-- Full-text index of message bodies (rowid = messages.id), for search.
CREATE VIRTUAL TABLE message_text USING fts5(body, tokenize = 'unicode61 remove_diacritics 2');
CREATE TRIGGER message_text_cleanup AFTER DELETE ON messages BEGIN
    DELETE FROM message_text WHERE rowid = old.id;
END;
"#,
    r#"
-- Replied-to (\Answered) and has-attachments markers for the message list.
-- Clearing modseq makes the next sync read every message's flags again.
ALTER TABLE messages ADD COLUMN answered INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN has_attachments INTEGER NOT NULL DEFAULT 0;
UPDATE folders SET modseq = NULL;
"#,
    r#"
-- Gmail labels (JSON list) shown as chips; read again on the next sync.
ALTER TABLE messages ADD COLUMN labels TEXT NOT NULL DEFAULT '[]';
UPDATE folders SET modseq = NULL;
"#,
    r#"
-- Messages waiting to be sent: scheduled, or kept while offline.
CREATE TABLE outbox (
    id         INTEGER PRIMARY KEY,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    send_at    INTEGER NOT NULL,
    next_try   INTEGER NOT NULL,
    attempts   INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    message    TEXT NOT NULL
);
"#,
    r#"
-- Keys senders announced with Autocrypt: the newest per address.
CREATE TABLE autocrypt (
    addr      TEXT PRIMARY KEY,
    keydata   BLOB NOT NULL,
    mutual    INTEGER NOT NULL,
    last_seen INTEGER NOT NULL
);
"#,
    r#"
-- Senders whose mail goes to Junk: an address, or "@domain".
CREATE TABLE blocked_senders (
    pattern TEXT PRIMARY KEY
);
"#,
    r#"
-- Snoozed messages: hidden until `until`, then back at the top of the
-- list (sorted at `until`); `notified` once the return was announced.
CREATE TABLE snoozed (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    until      INTEGER NOT NULL,
    notified   INTEGER NOT NULL DEFAULT 0
);
"#,
    r#"
-- A colour the user picked for a folder or label (0xRRGGBB), kept on this
-- computer only: IMAP has nowhere to store it.
ALTER TABLE folders ADD COLUMN color INTEGER;
"#,
    r#"
-- The server's own id for a message, on JMAP accounts (IMAP has the UID).
-- JMAP messages get UIDs made up locally, in date order, so the rest of the
-- cache works the same for both.
ALTER TABLE messages ADD COLUMN remote_id TEXT;
CREATE INDEX messages_by_remote_id ON messages (folder_id, remote_id);
"#,
    r#"
-- Contacts from the accounts' address books (CardDAV), one row per
-- address on a card; `href` is the card's path on the server.
CREATE TABLE address_book (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    href       TEXT NOT NULL,
    etag       TEXT,
    name       TEXT,
    email      TEXT NOT NULL,
    PRIMARY KEY (account_id, href, email)
);
CREATE INDEX address_book_by_email ON address_book (lower(email));
-- Each address book's sync token, for asking only what changed.
CREATE TABLE address_book_sync (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    book       TEXT NOT NULL,
    token      TEXT,
    PRIMARY KEY (account_id, book)
);
"#,
    r#"
-- The card's photo (image file bytes), repeated on each of its addresses.
-- Cards already cached are downloaded again to get theirs.
ALTER TABLE address_book ADD COLUMN photo BLOB;
UPDATE address_book SET etag = NULL;
DELETE FROM address_book_sync;
"#,
    r#"
-- Deleting a message looked through every reference of every message to
-- remove its own (minutes for a large account being removed).
CREATE INDEX refs_by_message ON refs (message_id);
"#,
    r#"
-- Photos the cards only link to (Google's) are downloaded now: the cached
-- cards are read again to get them.
UPDATE address_book SET etag = NULL;
DELETE FROM address_book_sync;
"#,
    r#"
-- Colleagues' photos from the organization's directory (Google
-- Workspace), by lower-case address; `url` tells when one changed.
CREATE TABLE directory_photo (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    email      TEXT NOT NULL,
    url        TEXT NOT NULL,
    photo      BLOB NOT NULL,
    PRIMARY KEY (account_id, email)
);
CREATE INDEX directory_photo_by_email ON directory_photo (email);
"#,
    r#"
-- How much of each folder is kept offline (NULL: the newest messages),
-- and whether bodies are downloaded ahead of time.
ALTER TABLE folders ADD COLUMN keep TEXT;
ALTER TABLE folders ADD COLUMN offline_bodies INTEGER NOT NULL DEFAULT 0;
-- Changes made while the server could not be reached, sent in order on
-- the next sync. `uids` and `change` are JSON.
CREATE TABLE pending_changes (
    id           INTEGER PRIMARY KEY,
    folder_id    INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uid_validity INTEGER,
    uids         TEXT NOT NULL,
    change       TEXT NOT NULL
);
"#,
    r#"
-- Facts about this database itself, such as the name its accounts'
-- passwords have in the keyring.
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
)
"#,
    r#"
-- The folder's place among the favourites at the top of the sidebar, of
-- all accounts together (NULL: not a favourite). Kept on this computer.
ALTER TABLE folders ADD COLUMN favourite INTEGER;
"#,
    r#"
-- Rules for new mail. `moves` with no folder: the folder is gone, and the
-- rule waits for another.
CREATE TABLE rules (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    field      TEXT NOT NULL,
    text       TEXT NOT NULL,
    moves      INTEGER NOT NULL,
    folder_id  INTEGER REFERENCES folders(id) ON DELETE SET NULL,
    mark_read  INTEGER NOT NULL,
    star       INTEGER NOT NULL
);
-- The newest message of each inbox that the rules have seen.
CREATE TABLE rule_progress (
    folder_id    INTEGER PRIMARY KEY REFERENCES folders(id) ON DELETE CASCADE,
    uid_validity INTEGER NOT NULL,
    uid          INTEGER NOT NULL
);
-- Messages sorted once, by a rule or by the user, and not again.
CREATE TABLE sorted (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    message_id TEXT NOT NULL,
    PRIMARY KEY (account_id, message_id)
) WITHOUT ROWID;
-- Accounts whose server ran Postnova's whole filter when last asked.
CREATE TABLE server_filters (
    account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE
);
"#,
];
