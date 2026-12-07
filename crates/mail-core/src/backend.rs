// SPDX-License-Identifier: GPL-3.0-only

//! A logged-in connection to an account's server, whatever protocol it
//! speaks. [`MailService`](crate::MailService) pools these and asks them to
//! fetch, flag, move and delete messages in terms of folders and message
//! UIDs, so the same service code can drive IMAP today and JMAP later.
//!
//! Syncing writes what it finds straight into the cache ([`Db`]).
//!
//! IMAP and JMAP. IMAP accounts send over SMTP, JMAP accounts through
//! the connection.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::{AccountConfig, Protocol};
use crate::db::{Db, FolderState};
use crate::error::{Error, Result};
use crate::imap::{self, Session};
use crate::jmap::Jmap;
use crate::models::{AccountId, Folder, FolderRole};

/// A message flag the app sets on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    /// Read.
    Seen,
    /// Starred.
    Flagged,
    /// Replied to.
    Answered,
}

impl Flag {
    fn imap(self) -> &'static str {
        match self {
            Self::Seen => "\\Seen",
            Self::Flagged => "\\Flagged",
            Self::Answered => "\\Answered",
        }
    }

    fn jmap(self) -> &'static str {
        match self {
            Self::Seen => "$seen",
            Self::Flagged => "$flagged",
            Self::Answered => "$answered",
        }
    }
}

pub use crate::imap::Credential;

/// What a wait for changes ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Something changed in the watched folder.
    Changed,
    /// Nothing happened in the time given.
    Quiet,
}

/// A logged-in connection to one account's server.
pub enum Connection {
    Imap(Session),
    Jmap(Jmap),
}

impl Connection {
    /// Logs in.
    pub async fn connect(config: &AccountConfig, credential: &Credential) -> Result<Self> {
        Ok(match config.protocol {
            Protocol::Imap => {
                Self::Imap(imap::connect(&config.imap, &config.username, credential).await?)
            }
            Protocol::Jmap => Self::Jmap(Jmap::connect(config, credential).await?),
        })
    }

    /// Logs in with a chosen silence limit: how long the server may say
    /// nothing before the connection is taken for dead. `None` for a
    /// connection that waits for changes, which is silent by design.
    pub async fn connect_with(
        config: &AccountConfig,
        credential: &Credential,
        silence: Option<Duration>,
    ) -> Result<Self> {
        Ok(match config.protocol {
            Protocol::Imap => Self::Imap(
                imap::connect_with(&config.imap, &config.username, credential, silence).await?,
            ),
            // Requests have their own time limits.
            Protocol::Jmap => Self::Jmap(Jmap::connect(config, credential).await?),
        })
    }

    /// Gives the connection the cache it syncs into, to look up the
    /// server's ids of cached messages (JMAP).
    pub fn attach(&mut self, db: Arc<Mutex<Db>>, account: AccountId) {
        if let Self::Jmap(jmap) = self {
            jmap.attach(db, account);
        }
    }

    /// Checks the connection still answers.
    pub async fn noop(&mut self) -> Result<()> {
        match self {
            Self::Imap(session) => Ok(session.noop().await?),
            // Each request is its own; nothing stays open to check.
            Self::Jmap(_) => Ok(()),
        }
    }

    /// Ends the session politely; errors do not matter any more.
    pub async fn logout(mut self) {
        match &mut self {
            Self::Imap(session) => {
                let _ = session.logout().await;
            }
            Self::Jmap(_) => {}
        }
    }

    /// One whole message (RFC 5322 bytes).
    pub async fn fetch_raw(&mut self, folder: &str, uid: u32) -> Result<Vec<u8>> {
        match self {
            Self::Imap(session) => imap::fetch_raw(session, folder, uid).await,
            Self::Jmap(jmap) => jmap.fetch_raw(folder, uid).await,
        }
    }

    /// Several whole messages in one request, by UID. Very large messages
    /// are left out.
    pub async fn fetch_raw_many(
        &mut self,
        folder: &str,
        uids: &[u32],
    ) -> Result<Vec<(u32, Vec<u8>)>> {
        match self {
            Self::Imap(session) => imap::fetch_raw_many(session, folder, uids).await,
            Self::Jmap(jmap) => jmap.fetch_raw_many(folder, uids).await,
        }
    }

    /// Sets or clears a flag on messages of one folder.
    pub async fn set_flag(
        &mut self,
        folder: &str,
        uids: &[u32],
        flag: Flag,
        on: bool,
    ) -> Result<()> {
        match self {
            Self::Imap(session) => imap::store_flags(session, folder, uids, flag.imap(), on).await,
            Self::Jmap(jmap) => jmap.set_keyword(folder, uids, flag.jmap(), on).await,
        }
    }

    /// Moves messages from one folder to another.
    pub async fn move_messages(&mut self, from: &str, uids: &[u32], to: &str) -> Result<()> {
        match self {
            Self::Imap(session) => imap::move_uids(session, from, uids, to).await,
            Self::Jmap(jmap) => jmap.move_messages(from, uids, to).await,
        }
    }

    /// Deletes messages for good.
    pub async fn delete_messages(&mut self, folder: &str, uids: &[u32]) -> Result<()> {
        match self {
            Self::Imap(session) => imap::delete_uids(session, folder, uids).await,
            Self::Jmap(jmap) => jmap.delete_messages(folder, uids).await,
        }
    }

    /// The account's folders: path, display name and role.
    pub async fn list_folders(&mut self) -> Result<Vec<(String, String, Option<FolderRole>)>> {
        match self {
            Self::Imap(session) => imap::list_folders(session).await,
            Self::Jmap(jmap) => jmap.list_folders().await,
        }
    }

    pub async fn create_folder(&mut self, path: &str) -> Result<()> {
        match self {
            Self::Imap(session) => imap::create_folder(session, path).await,
            Self::Jmap(jmap) => jmap.create_folder(path).await,
        }
    }

    pub async fn delete_folder(&mut self, path: &str) -> Result<()> {
        match self {
            Self::Imap(session) => imap::delete_folder(session, path).await,
            Self::Jmap(jmap) => jmap.delete_folder(path).await,
        }
    }

    /// Saves a message into a folder, marked read (e.g. a copy in Sent).
    pub async fn append(&mut self, folder: &str, raw: &[u8]) -> Result<()> {
        match self {
            Self::Imap(session) => imap::append(session, folder, raw).await,
            Self::Jmap(jmap) => jmap.import(folder, raw, &["$seen"]).await,
        }
    }

    // ---- sync ------------------------------------------------------------

    /// Whether the server can say which flags changed since a point
    /// (IMAP CONDSTORE), which makes checking a folder cheap.
    pub async fn tracks_changes(&mut self) -> Result<bool> {
        match self {
            Self::Imap(session) => imap::has_capability(session, "CONDSTORE").await,
            Self::Jmap(_) => Ok(false),
        }
    }

    /// The folder's state on the server (next UID, message count, and the
    /// change marker when `tracks_changes`), without opening it.
    pub async fn folder_state(
        &mut self,
        folder: &Folder,
        tracks_changes: bool,
    ) -> Result<FolderState> {
        match self {
            Self::Imap(session) => imap::status(session, &folder.path, tracks_changes).await,
            Self::Jmap(jmap) => jmap.folder_state(folder).await,
        }
    }

    /// Brings the cache's copy of the folder up to date: new messages'
    /// headers, removed messages, and the newest messages' flags (all
    /// flags unless `recent_flags`). Returns how many messages are new.
    pub async fn sync_folder(
        &mut self,
        db: &Mutex<Db>,
        folder: &Folder,
        recent_flags: bool,
    ) -> Result<usize> {
        match self {
            Self::Imap(session) => imap::sync_folder(session, db, folder, recent_flags).await,
            Self::Jmap(jmap) => jmap.sync_folder(db, folder, recent_flags).await,
        }
    }

    /// Applies the flag changes made since the change marker `since`.
    /// Returns how many messages changed.
    pub async fn sync_changes_since(
        &mut self,
        db: &Mutex<Db>,
        folder: &Folder,
        since: u64,
    ) -> Result<usize> {
        match self {
            Self::Imap(session) => imap::sync_flags_since(session, db, folder, since).await,
            // Never asked: JMAP does not offer `tracks_changes`.
            Self::Jmap(jmap) => jmap.sync_folder(db, folder, false).await.map(|_| 0),
        }
    }

    /// Downloads up to `batch` more of the folder's older headers. Returns
    /// how many came, and how many of how many the cache now holds.
    pub async fn download_older(
        &mut self,
        db: &Mutex<Db>,
        folder: &Folder,
        batch: u32,
    ) -> Result<(usize, u32, u32)> {
        match self {
            Self::Imap(session) => imap::backfill(session, db, folder, batch).await,
            Self::Jmap(jmap) => jmap.download_older(db, folder, batch).await,
        }
    }

    /// Finds messages on the server matching a search (with the app's
    /// operators) in one folder, and caches up to `limit` of those not
    /// downloaded yet. Returns how many were added.
    pub async fn search(
        &mut self,
        db: &Mutex<Db>,
        folder: &Folder,
        query: &str,
        limit: usize,
    ) -> Result<usize> {
        match self {
            Self::Imap(session) => imap::search_and_cache(session, db, folder, query, limit).await,
            Self::Jmap(jmap) => jmap.search(db, folder, query, limit).await,
        }
    }

    // ---- drafts ----------------------------------------------------------

    /// Saves a draft into the Drafts folder.
    pub async fn save_draft(&mut self, drafts: &str, raw: &[u8]) -> Result<()> {
        match self {
            Self::Imap(session) => {
                imap::append_flagged(session, drafts, "(\\Draft \\Seen)", raw).await
            }
            Self::Jmap(jmap) => jmap.import(drafts, raw, &["$draft", "$seen"]).await,
        }
    }

    /// Deletes the messages of a folder with this Message-ID (without angle
    /// brackets): an earlier save of the same draft. Returns how many.
    pub async fn delete_by_message_id(&mut self, folder: &str, message_id: &str) -> Result<usize> {
        match self {
            Self::Imap(session) => imap::delete_by_message_id(session, folder, message_id).await,
            Self::Jmap(jmap) => jmap.delete_by_message_id(folder, message_id).await,
        }
    }

    // ---- sending ---------------------------------------------------------

    /// Whether messages are sent through this connection (JMAP) rather
    /// than over SMTP.
    pub fn sends(&self) -> bool {
        matches!(self, Self::Jmap(_))
    }

    /// Sends a message and files a copy in `sent` (the Sent folder's
    /// path). Only where [`Self::sends`].
    pub async fn send(&mut self, message: &lettre::Message, sent: Option<&str>) -> Result<()> {
        match self {
            Self::Imap(_) => Err(Error::Message("IMAP does not send mail".into())),
            Self::Jmap(jmap) => {
                let envelope = message.envelope();
                let from = envelope
                    .from()
                    .map(ToString::to_string)
                    .ok_or_else(|| Error::Message("the message has no sender".into()))?;
                let to: Vec<String> = envelope.to().iter().map(ToString::to_string).collect();
                jmap.send(&message.formatted(), &from, &to, sent).await
            }
        }
    }

    // ---- push ------------------------------------------------------------

    /// Whether the server tells about changes as they happen (IMAP IDLE);
    /// without it the caller polls.
    pub async fn supports_push(&mut self) -> Result<bool> {
        match self {
            Self::Imap(session) => imap::has_capability(session, "IDLE").await,
            Self::Jmap(jmap) => Ok(jmap.supports_push()),
        }
    }

    /// Chooses the folder [`Self::wait_for_change`] watches.
    pub async fn watch(&mut self, folder: &str) -> Result<()> {
        match self {
            Self::Imap(session) => {
                session.select(folder).await?;
                Ok(())
            }
            // The event stream covers the whole account.
            Self::Jmap(_) => Ok(()),
        }
    }

    /// Waits until the watched folder changes or `refresh` passes. Each
    /// command to the server must answer within `command_timeout`. The
    /// connection is handed back for the next wait.
    pub async fn wait_for_change(
        self,
        refresh: Duration,
        command_timeout: Duration,
    ) -> Result<(Self, Change)> {
        use async_imap::extensions::idle::IdleResponse;
        match self {
            Self::Imap(session) => {
                let mut idle = session.idle();
                timed(command_timeout, idle.init()).await?;
                let response = {
                    let (wait, _stop) = idle.wait_with_timeout(refresh);
                    wait.await?
                };
                let mut session = timed(command_timeout, idle.done()).await?;
                imap::drain(&mut session);
                let change = match response {
                    IdleResponse::NewData(_) => Change::Changed,
                    IdleResponse::Timeout => Change::Quiet,
                    // The stream ended: the server closed the connection.
                    IdleResponse::ManualInterrupt => {
                        return Err(Error::Io(std::io::ErrorKind::ConnectionAborted.into()));
                    }
                };
                Ok((Self::Imap(session), change))
            }
            Self::Jmap(jmap) => {
                let change = if jmap.wait_for_change(refresh, command_timeout).await? {
                    Change::Changed
                } else {
                    Change::Quiet
                };
                Ok((Self::Jmap(jmap), change))
            }
        }
    }
}

/// `fut`, failing with [`Error::Timeout`] if it takes longer than `limit`.
async fn timed<T, E: Into<Error>>(
    limit: Duration,
    fut: impl std::future::Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    tokio::time::timeout(limit, fut)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(Into::into)
}
