// SPDX-License-Identifier: GPL-3.0-only

//! The façade the UI talks to. Reads come from the local cache; anything
//! that touches the network is async and reports progress as [`Event`]s.

mod accounts;
mod cache;
mod calendar;
mod drafts;
mod messages;
mod offline;
mod outbox;
mod push;
mod rules;
mod sync;

use crate::locked;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use crate::backend::{Change, Connection, Credential, Flag};
use crate::config::AccountConfig;
use crate::db::Db;
use crate::error::{Error, Result};
use crate::events::Event;

/// How long deleting or renaming a folder may take; Gmail is slow with large labels.
const SLOW_FOLDER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
use crate::models::*;
use crate::parse;
use crate::secrets::{Keyring, SecretStore};
use crate::smtp;

/// How many bodies to download ahead of time after each inbox sync, so the
/// newest messages open instantly and get a preview line.
const PREFETCH_BODIES: usize = 30;
/// Folders other than the inbox sync over this many connections at once.
const PARALLEL_SYNCS: usize = 3;
/// Pooled sessions per account.
const POOL_SIZE: usize = 4;
/// Connections per account for syncing, reading and the rest, besides the
/// inbox watcher and a few that open rarely (sending, folder changes).
/// Servers limit them, Gmail to 15 for every app on every device together.
const MAX_CONNECTIONS: usize = 6;
/// How long a task waits for one of them before opening one anyway, so
/// that a task holding one while asking for another cannot wait forever.
const CONNECTION_WAIT: Duration = Duration::from_secs(20);
/// A pooled session unused this long is checked with NOOP before reuse.
const POOL_CHECK_AFTER: Duration = Duration::from_secs(60);
/// Servers drop idle sessions after ~30 minutes; do not reuse older ones.
const POOL_MAX_IDLE: Duration = Duration::from_secs(20 * 60);
/// IDLE is re-issued this often; RFC 2177 asks for less than 29 minutes.
const IDLE_REFRESH: Duration = Duration::from_secs(10 * 60);
/// A connection that answered nothing for this long is taken for dead
/// (a network change can leave it open but silent): the operation fails,
/// the connection is dropped, and the next sync starts afresh.
const NOOP_TIMEOUT: Duration = Duration::from_secs(15);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// One folder's full sync (with older mail, it may download thousands of
/// headers).
const FOLDER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Changes arriving together (e.g. several messages) are synced once.
const IDLE_DEBOUNCE: Duration = Duration::from_millis(800);
/// Inbox polling interval for servers without IDLE.
const POLL_INTERVAL: Duration = Duration::from_secs(2 * 60);
/// Waits before asking the keyring again when it did not answer.
const KEYRING_RETRIES: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(10)];
/// Before asking again what the server could not do just now.
const RETRY_AFTER: Duration = Duration::from_secs(1);
/// Before logging in again when the server had too many connections: it
/// takes a while to notice ones that went away (after a suspend, say).
const BUSY_RETRY_AFTER: Duration = Duration::from_secs(20);
const RECONNECT_MIN: Duration = Duration::from_secs(5);
const RECONNECT_MAX: Duration = Duration::from_secs(5 * 60);

/// Idle sessions per account, with when each was last used.
/// Each account's spare sessions, with when they were last used. Wall-clock
/// time, not `Instant`: on Linux an `Instant` stands still while the
/// computer sleeps, so a session used just before a night's suspend looked
/// a second old on waking and was reused unchecked, long after the server
/// dropped it (Gmail then answers `NO System Error`).
type SessionPool = HashMap<AccountId, Vec<(Connection, std::time::SystemTime)>>;

/// Where [`MailService::move_messages`] puts messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Inbox,
    Archive,
    Junk,
    Trash,
    Folder(FolderId),
}

impl From<PendingDestination> for Destination {
    fn from(d: PendingDestination) -> Self {
        match d {
            PendingDestination::Inbox => Self::Inbox,
            PendingDestination::Archive => Self::Archive,
            PendingDestination::Junk => Self::Junk,
            PendingDestination::Trash => Self::Trash,
            PendingDestination::Folder(id) => Self::Folder(id),
        }
    }
}

impl From<Destination> for PendingDestination {
    fn from(d: Destination) -> Self {
        match d {
            Destination::Inbox => Self::Inbox,
            Destination::Archive => Self::Archive,
            Destination::Junk => Self::Junk,
            Destination::Trash => Self::Trash,
            Destination::Folder(id) => Self::Folder(id),
        }
    }
}

impl From<Flag> for PendingFlag {
    fn from(f: Flag) -> Self {
        match f {
            Flag::Seen => Self::Seen,
            Flag::Flagged => Self::Flagged,
            Flag::Answered => Self::Answered,
        }
    }
}

#[derive(Clone)]
pub struct MailService {
    db: Arc<Mutex<Db>>,
    /// A second connection, which only reads, for what the window asks:
    /// it need not wait while a sync writes, and a write can take seconds
    /// when the disk is busy. It sees all that was written before. (The
    /// same as `db` when that is in memory.)
    reads: Arc<Mutex<Db>>,
    /// Logged-in IMAP sessions kept for reuse; a login costs about a second.
    pool: Arc<Mutex<SessionPool>>,
    /// Each account's places for connections (see [`MAX_CONNECTIONS`]).
    places: Arc<Mutex<HashMap<AccountId, Arc<tokio::sync::Semaphore>>>>,
    /// Background inbox watchers (IDLE), one per account.
    watchers: Arc<Mutex<HashMap<AccountId, tokio::task::JoinHandle<()>>>>,
    /// Whether each account's server supports CONDSTORE.
    condstore: Arc<Mutex<HashMap<AccountId, bool>>>,
    /// Serializes OAuth token refreshes.
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
    /// One sync at a time per account.
    sync_locks: Arc<Mutex<HashMap<AccountId, Arc<tokio::sync::Mutex<()>>>>>,
    /// Stops the syncs under way (see [`Self::restart_syncs`]).
    sync_restart: Arc<tokio::sync::Notify>,
    secrets: Arc<dyn SecretStore>,
    events: broadcast::Sender<Event>,
    /// Wakes the outbox sender (a message was queued or is wanted now).
    outbox_wake: Arc<tokio::sync::Notify>,
    outbox_started: Arc<std::sync::atomic::AtomicBool>,
    /// Addresses already looked up in their Web Key Directory this run,
    /// so a composer does not ask their server again on every change.
    wkd_tried: Arc<Mutex<std::collections::HashSet<String>>>,
    /// When each account's address books were last synced.
    contacts_synced: Arc<Mutex<HashMap<AccountId, Instant>>>,
    /// Accounts whose server sorts new mail itself (Postnova's Sieve
    /// script is active, with every rule): the app leaves it alone.
    server_filters: Arc<Mutex<std::collections::HashSet<AccountId>>>,
    /// Accounts whose server filter was brought up to date this run.
    filters_checked: Arc<Mutex<std::collections::HashSet<AccountId>>>,
    /// Accounts found this run to have no address books or no calendars
    /// at the address guessed for them (see [`crate::dav::guessed`]).
    no_dav: Arc<Mutex<std::collections::HashSet<(AccountId, crate::dav::Service)>>>,
}

impl MailService {
    /// Opens the cache in the user's data directory with the system keyring.
    pub fn open_default() -> Result<Self> {
        let db = Db::open(&default_db_path())?;
        let keyring = Keyring::new(db.keyring_name()?);
        Ok(Self::with_db(db, Arc::new(keyring)))
    }

    pub fn open(path: &Path, secrets: Arc<dyn SecretStore>) -> Result<Self> {
        Ok(Self::with_db(Db::open(path)?, secrets))
    }

    pub fn with_db(db: Db, secrets: Arc<dyn SecretStore>) -> Self {
        let server_filters = db.server_filters().unwrap_or_default();
        let reads = db.reader();
        let db = Arc::new(Mutex::new(db));
        Self {
            reads: reads.map_or_else(|| db.clone(), |reads| Arc::new(Mutex::new(reads))),
            db,
            pool: Arc::default(),
            places: Arc::default(),
            watchers: Arc::default(),
            condstore: Arc::default(),
            refresh_lock: Arc::default(),
            sync_locks: Arc::default(),
            sync_restart: Arc::default(),
            secrets,
            events: broadcast::channel(64).0,
            outbox_wake: Arc::default(),
            outbox_started: Arc::default(),
            wkd_tried: Arc::default(),
            contacts_synced: Arc::default(),
            server_filters: Arc::new(Mutex::new(server_filters.into_iter().collect())),
            filters_checked: Arc::default(),
            no_dav: Arc::default(),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }
}

fn is_gmail(account: &Account) -> bool {
    account
        .config
        .imap
        .host
        .eq_ignore_ascii_case("imap.gmail.com")
}

pub fn default_db_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("postnova")
        .join("mail.sqlite3")
}

/// `fut`, or [`Error::Timeout`] when it takes longer than `limit`.
async fn within<T, E: Into<Error>>(
    limit: Duration,
    fut: impl std::future::Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    tokio::time::timeout(limit, fut)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(Into::into)
}

/// A sign-in that does not cover contacts or calendar (the boxes were left
/// unticked on the consent screen, or the token predates them) is refused;
/// say what to do about it rather than give a bare status code.
/// The words of the emails to a meeting's guests (the subject's start,
/// before the meeting's title).
#[derive(Debug, Clone, Default)]
pub struct InviteWording {
    pub invitation: String,
    pub updated: String,
    pub cancelled: String,
    /// Why a change counts as failed: the guests were not emailed.
    pub not_sent: String,
}

/// A change to a calendar, for [`MailService::change_event`]. Calendars
/// are given by their URL, as in [`crate::caldav::AgendaItem::calendar`].
#[derive(Debug, Clone)]
pub enum EventChange {
    Create {
        calendar: String,
        draft: crate::calendar::edit::Draft,
    },
    Edit {
        calendar: String,
        uid: String,
        /// Which occurrence of a recurring event was edited.
        occurrence: Option<chrono::DateTime<chrono::Utc>>,
        /// The start it was shown with.
        shown: crate::calendar::When,
        scope: crate::calendar::edit::Scope,
        draft: crate::calendar::edit::Draft,
    },
    Delete {
        calendar: String,
        uid: String,
        occurrence: Option<chrono::DateTime<chrono::Utc>>,
        scope: crate::calendar::edit::Scope,
    },
}

impl MailService {
    /// Whether to offer the account's address books or calendars: it has
    /// somewhere to look for them, and a guess there has not already found
    /// none.
    pub fn offers_dav(&self, account: &Account, service: crate::dav::Service) -> bool {
        crate::dav::account_start(&account.config, service).is_some()
            && !locked(&self.no_dav).contains(&(account.id, service))
    }

    /// Whether looking for the account's address books or calendars is
    /// known to find none.
    fn dav_known_absent(&self, account: &Account, service: crate::dav::Service) -> bool {
        crate::dav::guessed(&account.config, service)
            && locked(&self.no_dav).contains(&(account.id, service))
    }

    /// `e` from looking for the account's address books or calendars.
    /// At a guessed address it only means the server has none: `Ok`, and
    /// nothing to show. That is remembered, so they are not offered,
    /// unless the network was the problem.
    fn dav_absent_at_guess(
        &self,
        account: &Account,
        service: crate::dav::Service,
        e: Error,
    ) -> Result<()> {
        if !crate::dav::guessed(&account.config, service) {
            return Err(e);
        }
        tracing::info!(
            account = account.id,
            ?service,
            "none at the guessed address: {e}"
        );
        if !e.is_network() {
            locked(&self.no_dav).insert((account.id, service));
        }
        Ok(())
    }
}

fn dav_denied(account: &Account, e: Error) -> Error {
    match e {
        Error::Dav(403) if account.config.auth.is_oauth() => {
            Error::Auth("no access to contacts or calendar: sign in again and allow both".into())
        }
        e => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::{MemoryStore, SecretStore};

    /// A keyring that does not answer the first `silent` times it is asked.
    struct Restarting {
        silent: std::sync::atomic::AtomicUsize,
        asked: std::sync::atomic::AtomicUsize,
    }

    impl SecretStore for Restarting {
        fn set(&self, _: AccountId, _: &str) -> Result<()> {
            Ok(())
        }
        fn get(&self, _: AccountId) -> Result<String> {
            use std::sync::atomic::Ordering::SeqCst;
            let asked = self.asked.fetch_add(1, SeqCst);
            if asked < self.silent.load(SeqCst) {
                Err(Error::KeyringUnavailable)
            } else {
                Ok("secret".into())
            }
        }
        fn delete(&self, _: AccountId) -> Result<()> {
            Ok(())
        }
    }

    /// What the window shows is read while a sync is writing, without
    /// waiting for it, and what was written is seen at once.
    #[test]
    fn the_window_reads_while_a_sync_writes() {
        let dir = tempfile::tempdir().unwrap();
        let service = MailService::open(
            &dir.path().join("mail.sqlite3"),
            Arc::new(MemoryStore::default()),
        )
        .unwrap();
        locked(&service.db).block_sender("a@example.com").unwrap();
        assert_eq!(service.blocked_senders().unwrap(), ["a@example.com"]);

        let writing = locked(&service.db);
        let (done, answer) = std::sync::mpsc::channel();
        let window = service.clone();
        std::thread::spawn(move || {
            let _ = done.send((window.accounts().is_ok(), window.conversation(1).is_err()));
        });
        assert_eq!(
            answer.recv_timeout(Duration::from_secs(10)),
            Ok((true, true)),
            "the window waited for the sync"
        );
        drop(writing);
        // And it can only read.
        assert!(
            locked(&service.reads)
                .block_sender("b@example.com")
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_keyring_that_does_not_answer_is_asked_again() {
        use std::sync::atomic::Ordering::SeqCst;
        let account = |service: &MailService| {
            let config = crate::config::guess_config("Me", "me@example.org");
            locked(&service.db).insert_account(&config).unwrap()
        };
        // Restarting after a suspend: it answers the third time.
        let keyring = Arc::new(Restarting {
            silent: 2.into(),
            asked: 0.into(),
        });
        let service = MailService::with_db(Db::in_memory().unwrap(), keyring.clone());
        let a = account(&service);
        let credential = service.credential(&a).await.expect("the password");
        assert!(matches!(credential, Credential::Password(p) if p == "secret"));
        assert_eq!(keyring.asked.load(SeqCst), 3);

        // Gone for good: it says so after asking three times.
        let keyring = Arc::new(Restarting {
            silent: usize::MAX.into(),
            asked: 0.into(),
        });
        let service = MailService::with_db(Db::in_memory().unwrap(), keyring.clone());
        let a = account(&service);
        let failed = service.credential(&a).await;
        assert!(matches!(failed, Err(Error::KeyringUnavailable)));
        assert_eq!(keyring.asked.load(SeqCst), 3);
    }

    #[test]
    fn a_mail_server_without_calendars_is_not_an_error() {
        use crate::dav::Service::{CalDav, CardDav};
        let service =
            MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
        let mut config = crate::config::guess_config("Me", "me@example.org");
        config.imap.host = "mail.example.org".into();
        let account = locked(&service.db).insert_account(&config).unwrap();
        assert!(service.offers_dav(&account, CalDav));

        // The network failing says nothing about the server: still offered.
        let offline = Error::Io(std::io::Error::other("no route to host"));
        assert!(
            service
                .dav_absent_at_guess(&account, CalDav, offline)
                .is_ok()
        );
        assert!(service.offers_dav(&account, CalDav));

        // A server that answers 405 at the guessed address has none.
        assert!(
            service
                .dav_absent_at_guess(&account, CalDav, Error::Dav(405))
                .is_ok()
        );
        assert!(!service.offers_dav(&account, CalDav));
        assert!(service.dav_known_absent(&account, CalDav));
        assert!(
            service.offers_dav(&account, CardDav),
            "address books are found apart"
        );

        // An address the user gave is not a guess: its errors are shown.
        let mut given = account.clone();
        given.config.caldav = Some("https://dav.example.org/".into());
        assert!(
            service
                .dav_absent_at_guess(&given, CalDav, Error::Dav(405))
                .is_err()
        );
        assert!(!service.dav_known_absent(&given, CalDav));
    }

    #[test]
    fn nothing_of_a_removed_account_carries_over_to_the_next() {
        let secrets = Arc::new(MemoryStore::default());
        let service = MailService::with_db(Db::in_memory().unwrap(), secrets.clone());
        let config = crate::config::guess_config("Me", "me@example.org");
        let account = locked(&service.db).insert_account(&config).unwrap();
        secrets.set(account.id, "secret").unwrap();
        locked(&service.contacts_synced).insert(account.id, Instant::now());
        locked(&service.condstore).insert(account.id, true);
        locked(&service.server_filters).insert(account.id);
        locked(&service.filters_checked).insert(account.id);
        locked(&service.no_dav).insert((account.id, crate::dav::Service::CalDav));
        service.remove_account(account.id).unwrap();
        // Added again, it gets the same id: its contacts sync at once.
        let again = locked(&service.db).insert_account(&config).unwrap();
        assert_eq!(again.id, account.id);
        assert!(locked(&service.contacts_synced).is_empty());
        assert!(locked(&service.condstore).is_empty());
        assert!(locked(&service.server_filters).is_empty());
        assert!(locked(&service.filters_checked).is_empty());
        assert!(locked(&service.no_dav).is_empty());
    }
}
