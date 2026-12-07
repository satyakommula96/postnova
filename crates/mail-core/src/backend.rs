// SPDX-License-Identifier: GPL-3.0-only

//! A logged-in connection to an account's server, whatever protocol it
//! speaks. [`MailService`](crate::MailService) pools these and asks them to
//! fetch, flag, move and delete messages in terms of folders and message
//! UIDs, so the same service code can drive IMAP today and JMAP later.
//!
//! Only IMAP exists so far. Code not yet moved behind these methods (sync,
//! IDLE, drafts, sending) reaches the IMAP session through
//! [`Connection::imap`] meanwhile.

use crate::error::Result;
use crate::imap::{self, Session};
use crate::models::FolderRole;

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
}

/// A logged-in connection to one account's server.
pub enum Connection {
    Imap(Session),
}

impl Connection {
    /// The IMAP session, for code not yet moved behind this type.
    pub fn imap(&mut self) -> &mut Session {
        match self {
            Self::Imap(session) => session,
        }
    }

    /// Checks the connection still answers.
    pub async fn noop(&mut self) -> Result<()> {
        match self {
            Self::Imap(session) => Ok(session.noop().await?),
        }
    }

    /// Ends the session politely; errors do not matter any more.
    pub async fn logout(mut self) {
        match &mut self {
            Self::Imap(session) => {
                let _ = session.logout().await;
            }
        }
    }

    /// One whole message (RFC 5322 bytes).
    pub async fn fetch_raw(&mut self, folder: &str, uid: u32) -> Result<Vec<u8>> {
        match self {
            Self::Imap(session) => imap::fetch_raw(session, folder, uid).await,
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
        }
    }

    /// Moves messages from one folder to another.
    pub async fn move_messages(&mut self, from: &str, uids: &[u32], to: &str) -> Result<()> {
        match self {
            Self::Imap(session) => imap::move_uids(session, from, uids, to).await,
        }
    }

    /// Deletes messages for good.
    pub async fn delete_messages(&mut self, folder: &str, uids: &[u32]) -> Result<()> {
        match self {
            Self::Imap(session) => imap::delete_uids(session, folder, uids).await,
        }
    }

    /// The account's folders: path, display name and role.
    pub async fn list_folders(&mut self) -> Result<Vec<(String, String, Option<FolderRole>)>> {
        match self {
            Self::Imap(session) => imap::list_folders(session).await,
        }
    }

    pub async fn create_folder(&mut self, path: &str) -> Result<()> {
        match self {
            Self::Imap(session) => imap::create_folder(session, path).await,
        }
    }

    pub async fn delete_folder(&mut self, path: &str) -> Result<()> {
        match self {
            Self::Imap(session) => imap::delete_folder(session, path).await,
        }
    }

    /// Saves a message into a folder, marked read (e.g. a copy in Sent).
    pub async fn append(&mut self, folder: &str, raw: &[u8]) -> Result<()> {
        match self {
            Self::Imap(session) => imap::append(session, folder, raw).await,
        }
    }
}
