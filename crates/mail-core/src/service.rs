// SPDX-License-Identifier: GPL-3.0-only

//! The façade the UI talks to. Reads come from the local cache; anything
//! that touches the network is async and reports progress as [`Event`]s.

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

/// How long deleting a folder may take; Gmail is slow with large labels.
const DELETE_FOLDER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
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
const RECONNECT_MIN: Duration = Duration::from_secs(5);
const RECONNECT_MAX: Duration = Duration::from_secs(5 * 60);

/// Idle sessions per account, with when each was last used.
type SessionPool = HashMap<AccountId, Vec<(Connection, Instant)>>;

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
    /// Logged-in IMAP sessions kept for reuse; a login costs about a second.
    pool: Arc<Mutex<SessionPool>>,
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
    /// Accounts whose server files blocked senders' mail itself (Postnova's
    /// Sieve script is active): the app's own rule leaves them alone.
    server_filters: Arc<Mutex<std::collections::HashSet<AccountId>>>,
    /// Accounts whose server filter was brought up to date this run.
    filters_checked: Arc<Mutex<std::collections::HashSet<AccountId>>>,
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
        Self {
            db: Arc::new(Mutex::new(db)),
            pool: Arc::default(),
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
            server_filters: Arc::default(),
            filters_checked: Arc::default(),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    // ---- reads from the cache ------------------------------------------

    pub fn accounts(&self) -> Result<Vec<Account>> {
        self.db.lock().unwrap().accounts()
    }

    pub fn folders(&self, account: AccountId) -> Result<Vec<Folder>> {
        self.db.lock().unwrap().folders(account)
    }

    pub fn messages(&self, folder: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().messages(folder, limit)
    }

    pub fn unified_inbox(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().unified_inbox(limit)
    }

    /// Conversations in a folder (one entry each, newest first).
    pub fn threads(&self, folder: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().threads(folder, limit)
    }

    /// Conversations in every inbox.
    pub fn unified_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().unified_threads(limit)
    }

    /// Conversations in the folders with `role`, across all accounts.
    pub fn role_threads(&self, role: FolderRole, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().role_threads(role, limit)
    }

    /// Flagged conversations across all accounts.
    pub fn starred_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().starred_threads(limit)
    }

    pub fn starred_count(&self) -> Result<u32> {
        self.db.lock().unwrap().starred_count()
    }

    /// Searches every account's Inbox, Sent and Archive on the server and
    /// caches matches that were not downloaded yet, so local search finds
    /// them. Returns how many were added.
    pub async fn server_search(&self, query: &str) -> Result<usize> {
        const PER_FOLDER: usize = 25;
        let mut added = 0;
        // `in:` picks the folder; otherwise Inbox, Sent and Archive.
        let wanted = crate::search::Query::parse(query).folder;
        for account in self.accounts()? {
            let folders: Vec<Folder> = self
                .folders(account.id)?
                .into_iter()
                .filter(|f| match &wanted {
                    Some(name) => {
                        f.role.is_some_and(|r| r.as_str() == name)
                            || f.name.to_lowercase() == *name
                            || f.path.to_lowercase() == *name
                    }
                    None => matches!(
                        f.role,
                        Some(FolderRole::Inbox | FolderRole::Sent | FolderRole::Archive)
                    ),
                })
                .collect();
            let mut session = match self.session(&account).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(account = account.id, "server search skipped: {e}");
                    continue;
                }
            };
            let mut result = Ok(());
            for folder in &folders {
                match session.search(&self.db, folder, query, PER_FOLDER).await {
                    Ok(n) => added += n,
                    Err(e) => {
                        tracing::warn!(folder = folder.path, "server search failed: {e}");
                        result = Err(e);
                        break;
                    }
                }
            }
            self.release(account.id, session, &result);
            if added > 0 {
                self.emit(Event::MailboxChanged(account.id));
            }
        }
        Ok(added)
    }

    /// Brings the account's address books (CardDAV) into the cache.
    /// Returns how many cards changed.
    pub async fn sync_contacts(&self, id: AccountId) -> Result<usize> {
        let account = self.db.lock().unwrap().account(id)?;
        let config = &account.config;
        let Some(start) = crate::dav::account_start(config, crate::dav::Service::CardDav) else {
            return Ok(0);
        };
        let start = start?;
        let credential = self.credential(&account).await?;
        let dav = crate::dav::Dav::new(&config.username, &credential)?;
        let books = crate::carddav::address_books(&dav, &start)
            .await
            .map_err(|e| dav_denied(&account, e))?;
        let mut changed = 0;
        for book in &books {
            let path = book.path().to_owned();
            let token = self.db.lock().unwrap().book_token(id, &path)?;
            let db = self.db.clone();
            let changes = crate::carddav::sync(&dav, book, token.as_deref(), |href| {
                db.lock().unwrap().card_etag(id, href).ok().flatten()
            })
            .await?;
            changed += changes.cards.len() + changes.removed.len();
            self.db
                .lock()
                .unwrap()
                .apply_book_changes(id, &path, &changes)?;
        }
        let paths: Vec<String> = books.iter().map(|b| b.path().to_owned()).collect();
        self.db.lock().unwrap().retain_books(id, &paths)?;
        tracing::info!(
            account = id,
            books = books.len(),
            changed,
            "address books synced"
        );
        if changed > 0 {
            self.emit(Event::ContactsChanged(id));
        }
        Ok(changed)
    }

    /// Syncs the account's address books in the background, at most every
    /// half hour.
    fn sync_contacts_now_and_then(&self, id: AccountId) {
        const EVERY: Duration = Duration::from_secs(30 * 60);
        {
            let mut synced = self.contacts_synced.lock().unwrap();
            if synced.get(&id).is_some_and(|t| t.elapsed() < EVERY) {
                return;
            }
            synced.insert(id, Instant::now());
        }
        let service = self.clone();
        tokio::spawn(async move {
            if let Err(e) = service.sync_contacts(id).await {
                tracing::debug!(account = id, "no address books: {e}");
            }
            if let Err(e) = service.sync_directory_photos(id).await {
                // Signed in before the directory was asked for, or not a
                // Workspace account.
                tracing::info!(account = id, "no directory photos: {e}");
            }
        });
    }

    /// Colleagues' photos from the organization's directory, for Google
    /// accounts: new and changed ones are downloaded, those gone are
    /// forgotten. Returns how many changed.
    pub async fn sync_directory_photos(&self, id: AccountId) -> Result<usize> {
        use futures::StreamExt;
        /// Photos downloaded at most per sync; the rest come next time.
        const MAX_DOWNLOADS: usize = 2000;
        let account = self.db.lock().unwrap().account(id)?;
        if account.config.auth != crate::config::Auth::Google {
            return Ok(0);
        }
        let Credential::Token(token) = self.credential(&account).await? else {
            return Ok(0);
        };
        let people = crate::directory::people_with_photos(&token).await?;
        let saved = self.db.lock().unwrap().directory_photo_urls(id)?;
        let wanted: HashMap<String, String> = people
            .into_iter()
            .flat_map(|p| {
                let url = p.photo_url;
                p.emails.into_iter().map(move |e| (e, url.clone()))
            })
            .collect();
        let keep: HashSet<String> = wanted.keys().cloned().collect();
        let changed: Vec<(String, String)> = wanted
            .into_iter()
            .filter(|(email, url)| saved.get(email) != Some(url))
            .collect();
        let urls: HashSet<String> = changed
            .iter()
            .map(|(_, url)| url.clone())
            .take(MAX_DOWNLOADS)
            .collect();
        let http = crate::http::public_client()
            .ok_or_else(|| Error::Tls("could not set up HTTPS".into()))?;
        let photos: HashMap<String, Vec<u8>> = futures::stream::iter(urls)
            .map(|url| {
                let http = http.clone();
                async move {
                    let photo =
                        crate::http::fetch_image(&http, &url, crate::carddav::MAX_PHOTO).await;
                    (url, photo)
                }
            })
            .buffer_unordered(6)
            .filter_map(|(url, photo)| async move { Some((url, photo?)) })
            .collect()
            .await;
        let fresh: Vec<(String, String, Vec<u8>)> = changed
            .into_iter()
            .filter_map(|(email, url)| {
                let photo = photos.get(&url)?.clone();
                Some((email, url, photo))
            })
            .collect();
        let removed = saved.keys().filter(|e| !keep.contains(*e)).count();
        self.db
            .lock()
            .unwrap()
            .apply_directory_photos(id, &fresh, &keep)?;
        let count = fresh.len() + removed;
        tracing::info!(
            account = id,
            people = keep.len(),
            downloaded = fresh.len(),
            removed,
            "directory photos synced"
        );
        if count > 0 {
            self.emit(Event::ContactsChanged(id));
        }
        Ok(count)
    }

    /// Every card in the address books, by name.
    pub fn book_contacts(&self) -> Result<Vec<crate::models::BookContact>> {
        self.db.lock().unwrap().book_contacts()
    }

    /// The photo on an address-book card for this address (image file
    /// bytes), if there is one.
    pub fn contact_photo(&self, email: &str) -> Result<Option<Vec<u8>>> {
        self.db.lock().unwrap().contact_photo(email)
    }

    /// Address suggestions for the composer.
    pub fn contacts(&self, query: &str, limit: usize) -> Result<Vec<Address>> {
        self.db.lock().unwrap().contacts(query, limit)
    }

    /// Local search across all accounts (see [`Db::search`]).
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().search(query, limit)
    }

    /// All messages of a conversation, oldest first.
    pub fn conversation(&self, id: MessageId) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().conversation(id)
    }

    /// An attachment's (file name, MIME type, bytes), from the cached message.
    /// Hides a conversation's newest message until `until`, on this
    /// computer only (the server and other mail apps are not told).
    pub fn snooze(&self, id: MessageId, until: chrono::DateTime<chrono::Utc>) -> Result<()> {
        let account = self.account_of(id)?;
        self.db.lock().unwrap().snooze(id, until)?;
        self.emit(Event::MailboxChanged(account));
        Ok(())
    }

    pub fn unsnooze(&self, id: MessageId) -> Result<()> {
        let account = self.account_of(id)?;
        self.db.lock().unwrap().unsnooze(id)?;
        self.emit(Event::MailboxChanged(account));
        Ok(())
    }

    /// Messages snoozed and not yet back, soonest first.
    pub fn snoozed(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().snoozed(limit)
    }

    pub fn snoozed_count(&self) -> Result<u32> {
        self.db.lock().unwrap().snoozed_count()
    }

    /// Snoozed messages that have come back since last asked.
    pub fn take_returned(&self) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().take_returned()
    }

    fn account_of(&self, id: MessageId) -> Result<AccountId> {
        let db = self.db.lock().unwrap();
        let folder = db.message(id)?.folder_id;
        Ok(db.folder(folder)?.account_id)
    }

    /// Blocks a sender (`pattern`: an address or `@domain`): their mail
    /// in the inboxes goes to Junk now, and new mail from them as it
    /// arrives. Returns how many messages were moved.
    pub async fn block_sender(&self, pattern: &str) -> Result<usize> {
        let ids: Vec<MessageId> = {
            let db = self.db.lock().unwrap();
            db.block_sender(pattern)?;
            let blocked = db.blocked_senders()?;
            let mut ids = Vec::new();
            for account in db.accounts()? {
                if let Some(inbox) = db.folder_by_role(account.id, FolderRole::Inbox)? {
                    ids.extend(
                        db.messages(inbox.id, i64::MAX as usize)?
                            .into_iter()
                            .filter(|m| crate::models::is_blocked(&blocked, &m.from.email))
                            .map(|m| m.id),
                    );
                }
            }
            ids
        };
        // The servers that run filters get the new list too.
        let service = self.clone();
        tokio::spawn(async move { service.sync_filters().await });
        if !ids.is_empty() {
            self.move_messages(&ids, Destination::Junk).await?;
        }
        Ok(ids.len())
    }

    /// Writes the blocked senders into each account's server-side filter
    /// (a Sieve script), so the server files their mail in Junk even while
    /// Postnova is closed. The app's own rule stays for accounts whose
    /// server has no filters, or runs a script of the user's. Returns what
    /// became of it, account by account.
    pub async fn sync_filters(&self) -> Vec<(AccountId, Result<crate::sieve::Installed>)> {
        let (accounts, blocked) = {
            let db = self.db.lock().unwrap();
            (
                db.accounts().unwrap_or_default(),
                db.blocked_senders().unwrap_or_default(),
            )
        };
        let mut results = Vec::new();
        for account in accounts {
            let result = self.install_filter(&account, &blocked).await;
            self.filters_checked.lock().unwrap().insert(account.id);
            {
                let mut active = self.server_filters.lock().unwrap();
                if matches!(result, Ok(crate::sieve::Installed::Active)) {
                    active.insert(account.id);
                } else {
                    active.remove(&account.id);
                }
            }
            match &result {
                Ok(installed) => {
                    tracing::info!(account = account.id, ?installed, "server filter saved");
                }
                Err(e) => tracing::info!(account = account.id, "no server filter: {e}"),
            }
            results.push((account.id, result));
        }
        results
    }

    /// Once a run, brings the account's server filter up to date (it may
    /// have been changed elsewhere), in the background.
    fn check_filter(&self, account: &Account) {
        if !self.filters_checked.lock().unwrap().insert(account.id) {
            return;
        }
        let blocked = self
            .db
            .lock()
            .unwrap()
            .blocked_senders()
            .unwrap_or_default();
        if blocked.is_empty() {
            return;
        }
        let service = self.clone();
        let account = account.clone();
        tokio::spawn(async move {
            let result = service.install_filter(&account, &blocked).await;
            let mut active = service.server_filters.lock().unwrap();
            match result {
                Ok(crate::sieve::Installed::Active) => {
                    active.insert(account.id);
                }
                Ok(installed) => {
                    tracing::info!(account = account.id, ?installed, "server filter saved");
                    active.remove(&account.id);
                }
                Err(e) => {
                    tracing::debug!(account = account.id, "no server filter: {e}");
                    active.remove(&account.id);
                }
            }
        });
    }

    async fn install_filter(
        &self,
        account: &Account,
        blocked: &[String],
    ) -> Result<crate::sieve::Installed> {
        // The big providers offer no ManageSieve; no need to ask.
        if account.config.sieve.is_none()
            && crate::config::preset_for_email(&account.config.email)
                .is_some_and(|p| p.label != "Mailbox.org")
        {
            return Err(Error::Message("the provider has no server filters".into()));
        }
        let junk = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(account.id, FolderRole::Junk)?
            .map_or_else(|| "Junk".to_owned(), |f| f.path);
        let credential = self.credential(account).await?;
        crate::sieve::install(&account.config, &credential, |special_use| {
            crate::sieve::script(blocked, &junk, special_use)
        })
        .await
    }

    /// Lets a blocked sender's mail into the inbox again (what went to
    /// Junk stays there).
    pub fn unblock_sender(&self, pattern: &str) -> Result<()> {
        self.db.lock().unwrap().unblock_sender(pattern)
    }

    pub fn blocked_senders(&self) -> Result<Vec<String>> {
        self.db.lock().unwrap().blocked_senders()
    }

    /// Finds public keys for `emails` and imports them: first a key the
    /// address announced in mail it sent (Autocrypt), then its domain's
    /// Web Key Directory (asked once per run). Blocking (runs GnuPG):
    /// call off the UI thread. Returns the addresses a key was found for.
    pub fn find_keys(&self, gpg: &crate::crypto::Gpg, emails: &[String]) -> Vec<String> {
        let mut found = Vec::new();
        for email in emails {
            let email = email.trim().to_ascii_lowercase();
            let announced = self.db.lock().unwrap().autocrypt_key(&email).ok().flatten();
            if announced.is_some_and(|key| gpg.import_announced(&key, &email)) {
                tracing::info!("key found with Autocrypt");
                found.push(email);
                continue;
            }
            if !self.wkd_tried.lock().unwrap().insert(email.clone()) {
                continue;
            }
            if gpg.locate_by_wkd(&email) {
                tracing::info!("key found in a Web Key Directory");
                found.push(email);
            }
        }
        found
    }

    pub fn attachment(&self, id: MessageId, index: usize) -> Result<(String, String, Vec<u8>)> {
        let raw = self
            .db
            .lock()
            .unwrap()
            .raw_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        parse::attachment(&raw, index).ok_or(Error::NotFound("attachment"))
    }

    /// The message exactly as received (RFC 5322), downloaded first when
    /// it is not cached yet.
    pub async fn raw_message(&self, id: MessageId) -> Result<Vec<u8>> {
        if let Some(raw) = self.db.lock().unwrap().raw_body(id)? {
            return Ok(raw);
        }
        self.body(id).await?;
        self.db
            .lock()
            .unwrap()
            .raw_body(id)?
            .ok_or(Error::NotFound("downloaded message"))
    }

    /// The parsed body if it is already cached.
    pub fn cached_body(&self, id: MessageId) -> Result<Option<MessageBody>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .raw_body(id)?
            .map(|raw| parse::body(id, &raw)))
    }

    /// Checks the signature of and/or decrypts a signed or encrypted
    /// message (may ask for the passphrase). The opened body is not stored.
    pub async fn unlock(&self, id: MessageId) -> Result<crate::crypto::Unlocked> {
        let raw = self
            .db
            .lock()
            .unwrap()
            .raw_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        tokio::task::spawn_blocking(move || {
            crate::crypto::unlock(&crate::crypto::Gpg::default(), id, &raw)
        })
        .await
        .map_err(|e| Error::Message(e.to_string()))?
    }

    // ---- accounts ------------------------------------------------------

    /// Checks the IMAP login, then saves the account and its password.
    pub async fn add_account(&self, config: AccountConfig, password: String) -> Result<Account> {
        let credential = Credential::Password(password.clone());
        Connection::connect(&config, &credential)
            .await?
            .logout()
            .await;

        let account = self.db.lock().unwrap().insert_account(&config)?;
        tracing::info!(
            account = account.id,
            host = config.imap.host,
            "account added"
        );
        if let Err(e) = self.secrets.set(account.id, &password) {
            self.db.lock().unwrap().delete_account(account.id)?;
            return Err(e);
        }
        self.emit(Event::MailboxChanged(account.id));
        self.watch(account.id);
        Ok(account)
    }

    /// Saves edited account settings and colour. When the servers, user
    /// name or password change, the new login is checked first and the
    /// account's connections are restarted. The sign-in method and
    /// signature are kept as they are.
    pub async fn update_account(
        &self,
        id: AccountId,
        mut config: AccountConfig,
        password: Option<String>,
        color: [u8; 3],
    ) -> Result<Account> {
        let current = self.db.lock().unwrap().account(id)?;
        config.auth = current.config.auth.clone();
        config.sieve = current.config.sieve.clone();
        config.signature = current.config.signature.clone();
        // Not on the form: kept as they were.
        config.carddav = current.config.carddav.clone();
        config.caldav = current.config.caldav.clone();
        let password = password.filter(|p| !p.is_empty() && !config.auth.is_oauth());
        let login_changed = config.imap != current.config.imap
            || config.username != current.config.username
            || password.is_some();
        if login_changed {
            let credential = match &password {
                Some(p) => Credential::Password(p.clone()),
                None => self.credential(&current).await?,
            };
            Connection::connect(&config, &credential)
                .await?
                .logout()
                .await;
        }
        if let Some(p) = &password {
            self.secrets.set(id, p)?;
        }
        {
            let db = self.db.lock().unwrap();
            db.update_account_config(id, &config)?;
            db.set_account_color(id, color)?;
        }
        if login_changed {
            self.unwatch(id);
            self.pool.lock().unwrap().remove(&id);
            self.watch(id);
        }
        tracing::info!(account = id, login_changed, "account updated");
        self.emit(Event::MailboxChanged(id));
        Ok(Account { id, config, color })
    }

    /// Signs a Google or Microsoft account in again through the browser,
    /// for when its saved sign-in was revoked, expired or lost. The new
    /// sign-in is checked, saved and the account's connections restarted;
    /// its mail and settings stay.
    pub async fn sign_in_again(
        &self,
        id: AccountId,
        open_browser: impl FnOnce(&str) + Send,
    ) -> Result<Account> {
        let account = self.db.lock().unwrap().account(id)?;
        let provider = account.config.auth.provider().map_err(Error::Auth)?;
        let tokens = crate::oauth::sign_in(&provider, &account.config.email, open_browser).await?;
        let credential = Credential::Token(tokens.access_token.clone());
        Connection::connect(&account.config, &credential)
            .await?
            .logout()
            .await;
        self.secrets.set(id, &tokens.to_secret())?;
        self.unwatch(id);
        self.pool.lock().unwrap().remove(&id);
        self.watch(id);
        tracing::info!(account = id, provider = provider.name, "signed in again");
        self.emit(Event::MailboxChanged(id));
        Ok(account)
    }

    pub fn set_signature(&self, id: AccountId, signature: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        let mut account = db.account(id)?;
        account.config.signature = signature.trim_end().to_owned();
        db.update_account_config(id, &account.config)?;
        drop(db);
        self.emit(Event::MailboxChanged(id));
        Ok(())
    }

    /// Sets or clears (`None`) a folder's or label's colour.
    pub fn set_folder_color(&self, id: FolderId, color: Option<[u8; 3]>) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.set_folder_color(id, color)?;
        let account = db.folder(id)?.account_id;
        drop(db);
        self.emit(Event::MailboxChanged(account));
        Ok(())
    }

    pub fn remove_account(&self, id: AccountId) -> Result<()> {
        self.unwatch(id);
        self.pool.lock().unwrap().remove(&id);
        // A later account can get the same id: nothing of this one's may
        // carry over (its contacts would wait out this one's half hour).
        self.condstore.lock().unwrap().remove(&id);
        self.contacts_synced.lock().unwrap().remove(&id);
        self.server_filters.lock().unwrap().remove(&id);
        self.filters_checked.lock().unwrap().remove(&id);
        self.secrets.delete(id)?;
        self.db.lock().unwrap().delete_account(id)?;
        self.emit(Event::MailboxChanged(id));
        Ok(())
    }

    /// A logged-in session: reused from the pool when one is alive,
    /// otherwise a new login. Give it back with [`Self::release`].
    async fn session(&self, account: &Account) -> Result<Connection> {
        loop {
            let pooled = self
                .pool
                .lock()
                .unwrap()
                .get_mut(&account.id)
                .and_then(Vec::pop);
            let Some((mut session, last_used)) = pooled else {
                break;
            };
            let idle = last_used.elapsed();
            if idle > POOL_MAX_IDLE {
                continue;
            }
            let alive = idle < POOL_CHECK_AFTER
                || tokio::time::timeout(NOOP_TIMEOUT, session.noop())
                    .await
                    .is_ok_and(|r| r.is_ok());
            if alive {
                tracing::debug!(
                    account = account.id,
                    idle_s = idle.as_secs(),
                    "reusing IMAP session"
                );
                return Ok(session);
            }
        }
        let credential = self.credential(account).await?;
        Connection::connect(&account.config, &credential).await
    }

    /// The password, or a fresh OAuth access token (refreshed and saved
    /// when close to expiry).
    async fn credential(&self, account: &Account) -> Result<Credential> {
        if !account.config.auth.is_oauth() {
            return Ok(Credential::Password(self.secrets.get(account.id)?));
        }
        let _refreshing = self.refresh_lock.lock().await;
        let tokens = crate::oauth::Tokens::from_secret(&self.secrets.get(account.id)?)?;
        if !tokens.needs_refresh() {
            return Ok(Credential::Token(tokens.access_token));
        }
        let provider = account.config.auth.provider().map_err(Error::Auth)?;
        let fresh = crate::oauth::refresh(&provider, &tokens).await?;
        self.secrets.set(account.id, &fresh.to_secret())?;
        Ok(Credential::Token(fresh.access_token))
    }

    /// Adds an account that signs in through the browser. `open_browser`
    /// gets the provider's sign-in page URL.
    pub async fn add_oauth_account(
        &self,
        config: AccountConfig,
        open_browser: impl FnOnce(&str) + Send,
    ) -> Result<Account> {
        let provider = config.auth.provider().map_err(Error::Auth)?;
        let tokens = crate::oauth::sign_in(&provider, &config.email, open_browser).await?;
        self.save_oauth_account(config, tokens, &provider.name)
            .await
    }

    /// Adds a Google or Microsoft account from the sign-in alone: the
    /// person picks the account on the provider's page, and its address
    /// and name come back with the sign-in.
    pub async fn add_provider_account(
        &self,
        builtin: crate::oauth::Builtin,
        open_browser: impl FnOnce(&str) + Send,
    ) -> Result<Account> {
        use crate::config::Auth;
        use crate::oauth::Builtin;
        let provider = builtin.provider().map_err(Error::Auth)?;
        let (tokens, identity) = crate::oauth::sign_in_as(&provider, "", open_browser).await?;
        let identity = identity.ok_or_else(|| {
            Error::Auth(format!(
                "{} did not say which address signed in",
                provider.name
            ))
        })?;
        // The address was not typed, so it may be one already here (with a
        // password, say).
        let taken = self
            .db
            .lock()
            .unwrap()
            .accounts()?
            .iter()
            .any(|a| a.config.email.eq_ignore_ascii_case(&identity.email));
        if taken {
            return Err(Error::Message(format!(
                "{} is already in Postnova. Remove it first to sign in with {} instead.",
                identity.email, provider.name
            )));
        }
        let (host, auth) = match builtin {
            Builtin::Google => ("imap.gmail.com", Auth::Google),
            Builtin::Microsoft => ("outlook.office365.com", Auth::Microsoft),
        };
        let preset = crate::config::preset_for_server(host).ok_or(Error::NotFound("preset"))?;
        let name = identity.name.as_deref().unwrap_or(&identity.email);
        let mut config = preset.config(name, &identity.email);
        config.auth = auth;
        self.save_oauth_account(config, tokens, &provider.name)
            .await
    }

    /// Checks the login with fresh tokens, then saves the account and them.
    async fn save_oauth_account(
        &self,
        config: AccountConfig,
        tokens: crate::oauth::Tokens,
        provider: &str,
    ) -> Result<Account> {
        let credential = Credential::Token(tokens.access_token.clone());
        Connection::connect(&config, &credential)
            .await?
            .logout()
            .await;

        let account = self.db.lock().unwrap().insert_account(&config)?;
        tracing::info!(
            account = account.id,
            host = config.imap.host,
            provider,
            "account added"
        );
        if let Err(e) = self.secrets.set(account.id, &tokens.to_secret()) {
            self.db.lock().unwrap().delete_account(account.id)?;
            return Err(e);
        }
        self.emit(Event::MailboxChanged(account.id));
        self.watch(account.id);
        Ok(account)
    }

    /// Returns a session to the pool. Sessions that saw a network or protocol
    /// failure are dropped instead, since their state is unknown.
    fn release<T>(&self, account: AccountId, session: Connection, result: &Result<T>) {
        let healthy = match result {
            Ok(_) => true,
            Err(Error::Imap(
                async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_),
            )) => true,
            Err(Error::NotFound(_) | Error::Db(_)) => true,
            Err(_) => false,
        };
        if !healthy {
            return;
        }
        let mut pool = self.pool.lock().unwrap();
        let sessions = pool.entry(account).or_default();
        if sessions.len() < POOL_SIZE {
            sessions.push((session, Instant::now()));
        }
    }

    // ---- sync ----------------------------------------------------------

    pub async fn sync_all(&self) -> Result<()> {
        let mut first_error = None;
        for account in self.accounts()? {
            if let Err(e) = self.sync_account(account.id).await {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Stops every sync under way, for one started right after: when the
    /// network comes back, or on Retry, one may be stuck waiting on a dead
    /// connection. A stopped sync reports only that it stopped
    /// ([`Event::SyncStopped`]); the new one reports how it went.
    pub fn restart_syncs(&self) {
        self.sync_restart.notify_waiters();
    }

    pub async fn sync_account(&self, id: AccountId) -> Result<()> {
        // Listening before the sync starts, so a restart is never missed.
        let restart = self.sync_restart.notified();
        tokio::pin!(restart);
        restart.as_mut().enable();
        self.emit(Event::SyncStarted(id));
        let result = tokio::select! {
            result = self.sync_account_inner(id) => result,
            () = restart => {
                tracing::info!(account = id, "sync stopped, to start again");
                self.emit(Event::SyncStopped(id));
                return Ok(());
            }
        };
        match result {
            Ok(()) => {
                self.emit(Event::SyncFinished(id));
                Ok(())
            }
            Err(e) if e.is_network() => {
                tracing::info!(account = id, "sync: server not reachable: {e}");
                // The account's other pooled connections went the same way.
                self.pool.lock().unwrap().remove(&id);
                self.emit(Event::SyncOffline(id));
                Err(e)
            }
            Err(e) => {
                tracing::warn!(account = id, "sync failed: {e}");
                self.emit(Event::SyncFailed(id, e.to_string()));
                Err(e)
            }
        }
    }

    fn sync_lock(&self, id: AccountId) -> Arc<tokio::sync::Mutex<()>> {
        self.sync_locks
            .lock()
            .unwrap()
            .entry(id)
            .or_default()
            .clone()
    }

    async fn sync_account_inner(&self, id: AccountId) -> Result<()> {
        let lock = self.sync_lock(id);
        let _guard = lock.lock().await;
        let account = self.db.lock().unwrap().account(id)?;
        let started = std::time::Instant::now();
        tracing::info!(
            account = id,
            host = account.config.imap.host,
            "sync started"
        );
        self.sync_contacts_now_and_then(id);
        self.check_filter(&account);
        let mut session = self.session(&account).await?;

        let remote = session.list_folders().await;
        let remote = match remote {
            Ok(r) => {
                self.release(id, session, &Ok(()));
                r
            }
            Err(e) => return Err(e),
        };
        self.db.lock().unwrap().replace_folders(id, &remote)?;
        self.emit(Event::MailboxChanged(id));

        // Inbox first so it is usable (and notifies) as early as possible.
        // Then a cheap STATUS for every other folder on the same connection;
        // only folders that really changed get a full sync, spread over a
        // few extra connections.
        let folders = self.folders(id)?;
        let (inboxes, rest): (Vec<&Folder>, Vec<&Folder>) = folders
            .iter()
            .partition(|f| f.role == Some(FolderRole::Inbox));
        let mut session = self.session(&account).await?;
        // Changes made offline go first, so the sync does not undo them.
        let replayed = self.replay_changes(&account, &mut session).await;
        if replayed.is_err() {
            self.release(id, session, &replayed);
            return replayed;
        }
        let condstore = self.has_condstore(id, &mut session).await;
        let mut full: Vec<&Folder> = Vec::new();
        let mut result = Ok(());
        for folder in inboxes.iter().chain(&rest) {
            match within(
                COMMAND_TIMEOUT,
                self.quick_sync(&mut session, id, folder, condstore),
            )
            .await
            {
                Ok(true) => {}
                Ok(false) if folder.role == Some(FolderRole::Inbox) => {
                    result = within(
                        FOLDER_TIMEOUT,
                        self.full_sync(&mut session, id, folder, condstore),
                    )
                    .await;
                    if let Err(e) = &result {
                        tracing::warn!(folder = folder.path, "inbox sync failed: {e}");
                        break;
                    }
                }
                Ok(false) => full.push(folder),
                Err(e) => {
                    tracing::warn!(folder = folder.path, "status check failed: {e}");
                    result = Err(e);
                    break;
                }
            }
        }
        self.release(id, session, &result);
        result?;

        if !full.is_empty() {
            let lanes = PARALLEL_SYNCS.min(full.len());
            let mut chunks: Vec<Vec<&Folder>> = vec![Vec::new(); lanes];
            for (i, folder) in full.into_iter().enumerate() {
                chunks[i % lanes].push(folder);
            }
            let results = futures::future::join_all(
                chunks
                    .iter()
                    .map(|chunk| self.sync_lane(&account, chunk, condstore)),
            )
            .await;
            if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
                tracing::warn!(account = id, "some folders did not sync: {e}");
            }
        }

        tracing::info!(
            account = id,
            folders = folders.len(),
            ms = started.elapsed().as_millis() as u64,
            "sync finished"
        );
        Ok(())
    }

    /// Syncs folders one after another on one connection.
    /// Syncs only the inbox; used when IDLE reports a change.
    pub async fn sync_inbox(&self, id: AccountId) -> Result<()> {
        let lock = self.sync_lock(id);
        let _guard = lock.lock().await;
        let account = self.db.lock().unwrap().account(id)?;
        let Some(inbox) = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(id, FolderRole::Inbox)?
        else {
            return Ok(());
        };
        let started = Instant::now();
        let mut session = self.session(&account).await?;
        let replayed = self.replay_changes(&account, &mut session).await;
        if replayed.is_err() {
            self.release(id, session, &replayed);
            return replayed;
        }
        let condstore = self.has_condstore(id, &mut session).await;
        let result = match within(
            COMMAND_TIMEOUT,
            self.quick_sync(&mut session, id, &inbox, condstore),
        )
        .await
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                within(
                    FOLDER_TIMEOUT,
                    self.full_sync(&mut session, id, &inbox, condstore),
                )
                .await
            }
            Err(e) => Err(e),
        };
        self.release(id, session, &result);
        tracing::debug!(
            account = id,
            ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "inbox synced"
        );
        result
    }

    async fn has_condstore(&self, id: AccountId, session: &mut Connection) -> bool {
        if let Some(known) = self.condstore.lock().unwrap().get(&id) {
            return *known;
        }
        let supported = session.tracks_changes().await.unwrap_or(false);
        self.condstore.lock().unwrap().insert(id, supported);
        supported
    }

    // ---- push (IDLE) -----------------------------------------------------

    /// Starts watching every account's inbox. Must be called from within
    /// the tokio runtime.
    pub fn watch_all(&self) {
        for account in self.accounts().unwrap_or_default() {
            self.watch(account.id);
        }
    }

    /// Starts a background task that keeps an IDLE connection on the
    /// account's inbox and syncs it as soon as the server reports a change.
    pub fn watch(&self, id: AccountId) {
        let mut watchers = self.watchers.lock().unwrap();
        if watchers.get(&id).is_some_and(|h| !h.is_finished()) {
            return;
        }
        let service = self.clone();
        watchers.insert(
            id,
            tokio::spawn(async move { service.watch_loop(id).await }),
        );
    }

    /// Sets how much of a folder is kept on this computer. Mail already
    /// downloaded stays; more is fetched on the next sync.
    pub fn set_folder_offline(&self, id: FolderId, offline: Offline) -> Result<()> {
        let account = {
            let db = self.db.lock().unwrap();
            db.set_folder_offline(id, offline)?;
            db.folder(id)?.account_id
        };
        self.emit(Event::MailboxChanged(account));
        Ok(())
    }

    /// Keeps every folder whole (except Junk and Trash): what the old
    /// "Download all older mail" switch did, for those who had it on.
    pub fn keep_all_folders(&self) -> Result<()> {
        self.db.lock().unwrap().keep_all_folders()
    }

    /// Part of a folder's older mail (headers), as far back as the folder's
    /// offline choice asks for: a few thousand messages per sync.
    async fn backfill(&self, session: &mut Connection, account: AccountId, folder: &Folder) {
        const BATCH: u32 = 500;
        const BATCHES_PER_SYNC: usize = 10;
        let cutoff = match folder.offline.keep {
            Keep::Newest => return,
            Keep::All => None,
            Keep::Days(days) => Some(chrono::Utc::now() - chrono::Duration::days(i64::from(days))),
        };
        let reached = |service: &Self| {
            cutoff.is_some_and(|cutoff| {
                service
                    .db
                    .lock()
                    .unwrap()
                    .oldest_date(folder.id)
                    .ok()
                    .flatten()
                    .is_some_and(|oldest| oldest <= cutoff)
            })
        };
        let mut fetched_any = false;
        for _ in 0..BATCHES_PER_SYNC {
            if reached(self) {
                break;
            }
            match session.download_older(&self.db, folder, BATCH).await {
                Ok((fetched, have, total)) => {
                    if fetched == 0 {
                        break;
                    }
                    fetched_any = true;
                    self.emit(Event::Backfill(account, folder.name.clone(), have, total));
                    if have >= total {
                        break;
                    }
                }
                Err(e) => {
                    tracing::debug!(folder = folder.path, "older mail not downloaded: {e}");
                    break;
                }
            }
        }
        if fetched_any {
            self.emit(Event::MailboxChanged(account));
        }
    }

    /// Downloads the bodies of a folder's cached messages, newest first,
    /// when the folder is kept offline with bodies. Some hundreds per sync,
    /// so a large folder fills in over a few syncs.
    async fn download_bodies(&self, session: &mut Connection, account: AccountId, folder: &Folder) {
        const BATCH: usize = 25;
        const PER_SYNC: usize = 400;
        if !folder.offline.bodies {
            return;
        }
        // Messages too large to fetch are skipped over, not asked for again
        // and again.
        let mut skipped = 0;
        let mut stored = 0;
        while stored + skipped < PER_SYNC {
            let missing = match self
                .db
                .lock()
                .unwrap()
                .missing_bodies_from(folder.id, skipped, BATCH)
            {
                Ok(m) if !m.is_empty() => m,
                _ => break,
            };
            let uids: Vec<u32> = missing.iter().map(|(_, uid)| *uid).collect();
            let bodies = match session.fetch_offline_bodies(&folder.path, &uids).await {
                Ok(b) => b,
                Err(e) => {
                    tracing::debug!(folder = folder.path, "bodies not downloaded: {e}");
                    break;
                }
            };
            let mut got = 0;
            for (uid, raw) in bodies {
                if let Some((id, _)) = missing.iter().find(|(_, u)| *u == uid)
                    && self.store_body(*id, &raw).is_ok()
                {
                    got += 1;
                }
            }
            stored += got;
            skipped += missing.len() - got;
        }
        if stored > 0 {
            tracing::debug!(folder = folder.path, stored, "bodies kept offline");
            self.emit(Event::MailboxChanged(account));
        }
    }

    // ---- changes made offline ----------------------------------------------

    /// How many changes wait for the server.
    pub fn pending_count(&self) -> Result<u32> {
        self.db.lock().unwrap().pending_count()
    }

    /// Sends the account's changes made while offline, oldest first. Stops
    /// at a network error (they wait for the next sync); a change the
    /// server refuses is dropped, as the next sync shows the server's state.
    async fn replay_changes(&self, account: &Account, session: &mut Connection) -> Result<()> {
        let pending = self.db.lock().unwrap().pending_changes(account.id)?;
        if pending.is_empty() {
            return Ok(());
        }
        tracing::info!(
            account = account.id,
            count = pending.len(),
            "sending changes made offline"
        );
        for (id, folder, validity, uids, change) in pending {
            let now = self.db.lock().unwrap().uid_validity(folder.id)?;
            // The folder was renumbered: these UIDs mean other messages now.
            if validity.is_some() && now.is_some() && validity != now {
                self.db.lock().unwrap().done_change(id)?;
                continue;
            }
            let result = match change {
                PendingChange::Flag { flag, on } => {
                    let flag = match flag {
                        PendingFlag::Seen => Flag::Seen,
                        PendingFlag::Flagged => Flag::Flagged,
                        PendingFlag::Answered => Flag::Answered,
                    };
                    session.set_flag(&folder.path, &uids, flag, on).await
                }
                PendingChange::Move(dest) => {
                    self.move_group(session, account, &folder, &uids, dest.into())
                        .await
                }
                PendingChange::Delete => self.delete_group(session, account, &folder, &uids).await,
            };
            match result {
                Err(e) if e.is_network() => return Err(e),
                Err(e) => tracing::warn!(
                    folder = folder.path,
                    "a change made offline was refused: {e}"
                ),
                Ok(()) => {}
            }
            self.db.lock().unwrap().done_change(id)?;
        }
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Keeps a change for later when `result` failed for want of a
    /// network; it counts as done then.
    fn queue_if_offline(
        &self,
        result: Result<()>,
        folder: FolderId,
        uids: &[u32],
        change: PendingChange,
    ) -> Result<bool> {
        match result {
            Ok(()) => Ok(false),
            Err(e) if e.is_network() => {
                tracing::info!(
                    folder,
                    count = uids.len(),
                    "offline: change kept to send later"
                );
                self.db
                    .lock()
                    .unwrap()
                    .queue_change(folder, uids, &change)?;
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }

    // ---- outbox -----------------------------------------------------------

    /// Keeps `out` in the outbox, sent from `account` at `send_at` (now, for
    /// a message that could not go out yet).
    pub fn queue_message(
        &self,
        account: AccountId,
        out: &Outgoing,
        send_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<i64> {
        let id = self.db.lock().unwrap().queue(account, out, send_at)?;
        tracing::info!(id, at = %send_at, "message queued");
        self.emit(Event::OutboxChanged);
        self.outbox_wake.notify_one();
        Ok(id)
    }

    /// Sends `out` now; when the server cannot be reached, keeps it in the
    /// outbox to try again. `Ok(true)` when it was queued.
    pub async fn send_or_queue(&self, account: AccountId, out: Outgoing) -> Result<bool> {
        match self.send(account, out.clone()).await {
            Ok(()) => Ok(false),
            Err(e) if e.is_retryable() => {
                tracing::info!("could not send now, keeping it in the outbox: {e}");
                let now = chrono::Utc::now();
                let id = self.db.lock().unwrap().queue(account, &out, now)?;
                self.db.lock().unwrap().queue_failed(
                    id,
                    &e.to_string(),
                    now + chrono::Duration::seconds(60),
                )?;
                self.emit(Event::OutboxChanged);
                self.outbox_wake.notify_one();
                Ok(true)
            }
            // Not queued: it may already have been delivered.
            Err(e) if e.may_have_been_sent() => Err(Error::Message(format!(
                "{e}. The message may have been sent anyway: check Sent before sending it again."
            ))),
            Err(e) => Err(e),
        }
    }

    /// Messages waiting to be sent.
    pub fn outbox(&self) -> Result<Vec<crate::db::Queued>> {
        self.db.lock().unwrap().outbox()
    }

    /// Takes a message out of the outbox, returning it (to edit).
    pub fn unqueue(&self, id: i64) -> Result<Option<crate::db::Queued>> {
        let db = self.db.lock().unwrap();
        let item = db.outbox()?.into_iter().find(|q| q.id == id);
        db.unqueue(id)?;
        drop(db);
        self.emit(Event::OutboxChanged);
        Ok(item)
    }

    /// Sends a queued message at once (or tries again after a failure).
    pub fn send_queued_now(&self, id: i64) -> Result<()> {
        self.db.lock().unwrap().queue_now(id)?;
        self.outbox_wake.notify_one();
        Ok(())
    }

    /// Starts the task that sends due outbox messages, retrying ones that
    /// could not reach the server. Must be called from within the tokio
    /// runtime; later calls do nothing.
    pub fn run_outbox(&self) {
        use std::sync::atomic::Ordering;
        if self.outbox_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move { service.outbox_loop().await });
    }

    async fn outbox_loop(&self) {
        const LONGEST_WAIT: Duration = Duration::from_secs(60);
        loop {
            let now = chrono::Utc::now();
            let items = self.outbox().unwrap_or_default();
            for item in items
                .iter()
                .filter(|q| q.send_at <= now && q.next_try <= now)
            {
                let subject = item.message.subject.clone();
                match self.send(item.account, item.message.clone()).await {
                    Ok(()) => {
                        let _ = self.db.lock().unwrap().unqueue(item.id);
                        tracing::info!(id = item.id, "queued message sent");
                        self.emit(Event::OutboxSent(item.account, subject));
                    }
                    Err(e) => {
                        // Network trouble: try again, less and less often.
                        // A rejection waits for the user (Send now, or edit).
                        // A send that broke part-way may have been delivered:
                        // never repeated without the user.
                        let wait = if e.is_retryable() {
                            chrono::Duration::seconds((60_i64 << item.attempts.min(6)).min(3600))
                        } else {
                            chrono::Duration::days(365 * 100)
                        };
                        let note = if e.may_have_been_sent() {
                            format!(
                                "{e}. It may have been sent anyway: check Sent before Send now."
                            )
                        } else {
                            e.to_string()
                        };
                        tracing::warn!(
                            id = item.id,
                            retry = e.is_retryable(),
                            "queued message not sent: {e}"
                        );
                        let _ = self.db.lock().unwrap().queue_failed(
                            item.id,
                            &note,
                            chrono::Utc::now() + wait,
                        );
                    }
                }
                self.emit(Event::OutboxChanged);
            }
            // Sleep until the next message is due, or something changes.
            let next = self
                .outbox()
                .unwrap_or_default()
                .iter()
                .map(|q| q.send_at.max(q.next_try))
                .min();
            let wait = next
                .map(|at| (at - chrono::Utc::now()).to_std().unwrap_or_default())
                .unwrap_or(LONGEST_WAIT)
                .min(LONGEST_WAIT);
            let _ = tokio::time::timeout(wait, self.outbox_wake.notified()).await;
        }
    }

    /// Restarts every inbox watcher, e.g. after the computer wakes up: an
    /// IDLE connection from before suspend may be silently dead.
    pub fn rewatch_all(&self) {
        // The network is probably back: try waiting messages too.
        self.outbox_wake.notify_one();
        // Pooled connections are as likely dead. One used in the last
        // minute is reused unchecked, so the next sync would wait out the
        // read timeout on it and report being offline again.
        self.pool.lock().unwrap().clear();
        for account in self.accounts().unwrap_or_default() {
            self.unwatch(account.id);
            self.watch(account.id);
        }
    }

    pub fn unwatch(&self, id: AccountId) {
        if let Some(handle) = self.watchers.lock().unwrap().remove(&id) {
            handle.abort();
            tracing::debug!(account = id, "stopped watching");
        }
    }

    async fn watch_loop(&self, id: AccountId) {
        let mut backoff = RECONNECT_MIN;
        loop {
            let started = Instant::now();
            match self.watch_once(id).await {
                Ok(()) => tracing::debug!(account = id, "watch connection ended"),
                Err(Error::NotFound("account")) => return,
                // Waited for the folder list: try again at once.
                Err(Error::NotFound("inbox")) => continue,
                Err(e) => tracing::warn!(
                    account = id,
                    retry_s = backoff.as_secs(),
                    "inbox watch failed: {e}"
                ),
            }
            if started.elapsed() > Duration::from_secs(120) {
                backoff = RECONNECT_MIN;
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    }

    async fn watch_once(&self, id: AccountId) -> Result<()> {
        // Listened to first, so a folder list made in between is not missed.
        let mut events = self.subscribe();
        let account = self.db.lock().unwrap().account(id)?;
        let Some(inbox) = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(id, FolderRole::Inbox)?
        else {
            // Folders not listed yet (a new account): start as soon as the
            // first sync lists them, rather than after a fixed wait.
            let _ = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    match events.recv().await {
                        Ok(Event::MailboxChanged(a)) if a == id => return,
                        Err(broadcast::error::RecvError::Closed) => return,
                        _ => {}
                    }
                }
            })
            .await;
            return Err(Error::NotFound("inbox"));
        };
        // A dedicated connection: one waiting for changes cannot do other
        // work. It is silent while waiting, so its commands are timed one by
        // one.
        let credential = self.credential(&account).await?;
        let mut session = Connection::connect_with(&account.config, &credential, None).await?;

        if !within(COMMAND_TIMEOUT, session.supports_push()).await? {
            tracing::info!(
                account = id,
                every_s = POLL_INTERVAL.as_secs(),
                "server has no IDLE; polling inbox"
            );
            drop(session);
            loop {
                tokio::time::sleep(POLL_INTERVAL).await;
                self.sync_inbox(id).await?;
            }
        }

        within(COMMAND_TIMEOUT, session.watch(&inbox.path)).await?;
        tracing::info!(account = id, "watching inbox with IDLE");
        // IDLE reports only changes from now on: catch up on mail that came
        // while this connection was being set up (at start, after a dropped
        // connection, after waking up).
        if let Err(e) = self.sync_inbox(id).await {
            tracing::warn!(account = id, "inbox catch-up before IDLE failed: {e}");
        }
        loop {
            let change;
            (session, change) = session
                .wait_for_change(IDLE_REFRESH, COMMAND_TIMEOUT)
                .await?;
            match change {
                Change::Changed => {
                    tracing::debug!(account = id, "IDLE: inbox changed");
                    tokio::time::sleep(IDLE_DEBOUNCE).await;
                    if let Err(e) = self.sync_inbox(id).await {
                        tracing::warn!(account = id, "inbox sync after IDLE failed: {e}");
                    }
                }
                Change::Quiet => tracing::debug!(account = id, "IDLE refresh"),
            }
        }
    }

    /// Fully syncs folders one after another on one connection.
    async fn sync_lane(
        &self,
        account: &Account,
        folders: &[&Folder],
        condstore: bool,
    ) -> Result<()> {
        let mut session = self.session(account).await?;
        let mut result = Ok(());
        for folder in folders {
            result = within(
                FOLDER_TIMEOUT,
                self.full_sync(&mut session, account.id, folder, condstore),
            )
            .await;
            if let Err(e) = &result {
                tracing::warn!(folder = folder.path, "folder sync failed: {e}");
                if !matches!(e, Error::Imap(async_imap::error::Error::No(_))) {
                    break; // the connection is probably gone
                }
                result = Ok(());
            }
        }
        self.release(account.id, session, &result);
        result
    }

    /// Handles a folder with STATUS alone when possible. Returns false when
    /// it needs a full sync (new or removed messages, or no CONDSTORE).
    ///
    /// Gmail's mod-sequence is account-wide, so it moves whenever anything
    /// changes anywhere; same UIDNEXT and count then means only flags can
    /// differ, which CHANGEDSINCE fetches cheaply.
    async fn quick_sync(
        &self,
        session: &mut Connection,
        account: AccountId,
        folder: &Folder,
        condstore: bool,
    ) -> Result<bool> {
        if !condstore {
            return Ok(false);
        }
        let now = session.folder_state(folder, condstore).await?;
        let before = self.db.lock().unwrap().folder_state(folder.id)?;
        let Some(since) = before.modseq else {
            return Ok(false);
        };
        if now.uid_next != before.uid_next
            || now.messages != before.messages
            || now.modseq.is_none()
        {
            return Ok(false);
        }
        if now.modseq != Some(since) {
            let changed = session.sync_changes_since(&self.db, folder, since).await?;
            if changed > 0 {
                self.emit(Event::MailboxChanged(account));
            }
        } else {
            tracing::debug!(folder = folder.path, "unchanged, skipped");
        }
        // Older mail is fetched even when nothing changed: otherwise turning
        // on full history would do nothing for a quiet folder until new mail
        // arrived in it.
        let missing = now.messages.is_some_and(|total| {
            (self
                .db
                .lock()
                .unwrap()
                .uids(folder.id)
                .map_or(0, |u| u.len()) as u32)
                < total
        });
        self.db.lock().unwrap().set_folder_state(folder.id, now)?;
        if missing {
            self.backfill(session, account, folder).await;
        }
        self.download_bodies(session, account, folder).await;
        Ok(true)
    }

    /// Full sync, then records the server state for the next quick check.
    async fn full_sync(
        &self,
        session: &mut Connection,
        account: AccountId,
        folder: &Folder,
        condstore: bool,
    ) -> Result<()> {
        let now = session.folder_state(folder, condstore).await?;
        let since = self.db.lock().unwrap().folder_state(folder.id)?.modseq;
        // With CONDSTORE only the newest messages' flags are re-read; flag
        // changes to older ones since the last sync come from CHANGEDSINCE.
        let changes_since = since.filter(|_| condstore);
        self.sync_one(session, account, folder, changes_since.is_some())
            .await?;
        if let Some(since) = changes_since
            && session.sync_changes_since(&self.db, folder, since).await? > 0
        {
            self.emit(Event::MailboxChanged(account));
        }
        // Changes after the STATUS show up as a difference next time.
        self.db.lock().unwrap().set_folder_state(folder.id, now)?;
        Ok(())
    }

    async fn sync_one(
        &self,
        session: &mut Connection,
        account: AccountId,
        folder: &Folder,
        recent_flags: bool,
    ) -> Result<()> {
        // Never synced (no UIDVALIDITY recorded yet): its mail is the initial
        // download, not new mail. An empty folder that was synced before
        // still announces its first arrival.
        let first_sync = self.db.lock().unwrap().uid_validity(folder.id)?.is_none();
        let new = session.sync_folder(&self.db, folder, recent_flags).await?;
        if new > 0 {
            self.emit(Event::MailboxChanged(account));
        }
        self.backfill(session, account, folder).await;
        self.download_bodies(session, account, folder).await;
        match folder.role {
            Some(FolderRole::Inbox) => {
                // Bodies first, so notifications can show a preview.
                self.prefetch(session, folder).await;
                self.emit(Event::MailboxChanged(account));
            }
            // The user's own folders (and Gmail labels) report new mail
            // too; the app notifies for the ones it was asked to.
            None => {}
            Some(_) => return Ok(()),
        }
        if new > 0 && !first_sync {
            let mut fresh: Vec<MessageSummary> = self
                .messages(folder.id, new)?
                .into_iter()
                .filter(|m| m.unread)
                .collect();
            // Blocked senders' new mail goes to Junk, without a notice:
            // here, when the server does not do it itself.
            if folder.role == Some(FolderRole::Inbox)
                && !self.server_filters.lock().unwrap().contains(&account)
            {
                let blocked = self.db.lock().unwrap().blocked_senders()?;
                let (junk, kept): (Vec<_>, Vec<_>) = fresh
                    .into_iter()
                    .partition(|m| crate::models::is_blocked(&blocked, &m.from.email));
                fresh = kept;
                if !junk.is_empty() {
                    let ids: Vec<MessageId> = junk.iter().map(|m| m.id).collect();
                    tracing::info!(
                        account,
                        count = ids.len(),
                        "mail from blocked senders to junk"
                    );
                    let service = self.clone();
                    tokio::spawn(async move {
                        if let Err(e) = service.move_messages(&ids, Destination::Junk).await {
                            tracing::warn!("could not move blocked mail to junk: {e}");
                        }
                    });
                }
            }
            if !fresh.is_empty() {
                tracing::info!(account, count = fresh.len(), "new mail");
                self.emit(Event::NewMail(account, fresh));
            }
        }
        Ok(())
    }

    async fn prefetch(&self, session: &mut Connection, folder: &Folder) {
        let Ok(missing) = self
            .db
            .lock()
            .unwrap()
            .missing_bodies(folder.id, PREFETCH_BODIES)
        else {
            return;
        };
        if missing.is_empty() {
            return;
        }
        let uids: Vec<u32> = missing.iter().map(|(_, uid)| *uid).collect();
        match session.fetch_raw_many(&folder.path, &uids).await {
            Ok(bodies) => {
                for (uid, raw) in bodies {
                    if let Some((id, _)) = missing.iter().find(|(_, u)| *u == uid) {
                        let _ = self.store_body(*id, &raw);
                    }
                }
            }
            Err(e) => tracing::debug!(folder = folder.path, "prefetch failed: {e}"),
        }
    }

    fn store_body(&self, id: MessageId, raw: &[u8]) -> Result<MessageBody> {
        let body = parse::body(id, raw);
        let db = self.db.lock().unwrap();
        db.store_body(id, raw, &parse::preview(&body.text), &body.text)?;
        db.set_has_attachments(id, !body.attachments.is_empty())?;
        // A key the sender announced, kept for when the user writes to
        // them encrypted. Not from junk: anyone can claim any address.
        if let Some(announced) = crate::autocrypt::from_message(raw)
            && let Ok(summary) = db.message(id)
            && db
                .folder(summary.folder_id)
                .is_ok_and(|f| f.role != Some(FolderRole::Junk))
            && let Err(e) = db.remember_autocrypt(&announced, summary.date)
        {
            tracing::debug!("could not keep an Autocrypt key: {e}");
        }
        Ok(body)
    }

    // ---- messages ------------------------------------------------------

    /// The message body, from the cache or downloaded.
    pub async fn body(&self, id: MessageId) -> Result<MessageBody> {
        if let Some(body) = self.cached_body(id)? {
            return Ok(body);
        }
        let (account, folder, uid) = self.locate(id)?;
        let mut session = self.session(&account).await?;
        let raw = session.fetch_raw(&folder.path, uid).await;
        self.release(account.id, session, &raw);
        self.store_body(id, &raw?)
    }

    /// Bodies for several messages: cached ones at once, the rest in one
    /// request per folder. Very large messages are skipped (open them to
    /// load them); failures just leave a message out.
    pub async fn load_bodies(&self, ids: &[MessageId]) -> Vec<MessageBody> {
        let mut out = Vec::new();
        let mut missing: Vec<MessageId> = Vec::new();
        for id in ids {
            match self.cached_body(*id) {
                Ok(Some(body)) => out.push(body),
                _ => missing.push(*id),
            }
        }
        let Ok(groups) = self.group(&missing) else {
            return out;
        };
        for ((account, folder), uids) in groups {
            let Ok((account, folder)) = self.account_folder(account, folder) else {
                continue;
            };
            let Ok(mut session) = self.session(&account).await else {
                continue;
            };
            let result = session.fetch_raw_many(&folder.path, &uids).await;
            self.release(account.id, session, &result);
            let Ok(raws) = result else { continue };
            let by_uid: HashMap<u32, MessageId> = {
                let db = self.db.lock().unwrap();
                missing
                    .iter()
                    .filter_map(|id| db.message(*id).ok())
                    .filter(|m| m.folder_id == folder.id)
                    .map(|m| (m.uid, m.id))
                    .collect()
            };
            for (uid, raw) in raws {
                if let Some(id) = by_uid.get(&uid)
                    && let Ok(body) = self.store_body(*id, &raw)
                {
                    out.push(body);
                }
            }
        }
        out
    }

    pub async fn set_unread(&self, id: MessageId, unread: bool) -> Result<()> {
        self.set_flag(id, Flag::Seen, !unread, |db| db.set_unread(id, unread))
            .await
    }

    /// Marks many messages read or unread: one cache update, then one
    /// `UID STORE` per folder.
    pub async fn set_unread_many(&self, ids: &[MessageId], unread: bool) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let groups = self.group(ids)?;
        {
            let db = self.db.lock().unwrap();
            for id in ids {
                db.set_unread(*id, unread)?;
            }
        }
        for (account, _) in groups.keys() {
            self.emit(Event::MailboxChanged(*account));
        }
        tracing::info!(count = ids.len(), unread, "marking messages");
        let mut result = Ok(());
        for ((account, folder), uids) in groups {
            let (account, folder) = self.account_folder(account, folder)?;
            let stored = async {
                let mut session = self.session(&account).await?;
                let stored = session
                    .set_flag(&folder.path, &uids, Flag::Seen, !unread)
                    .await;
                self.release(account.id, session, &stored);
                stored
            }
            .await;
            let change = PendingChange::Flag {
                flag: PendingFlag::Seen,
                on: !unread,
            };
            if let Err(e) = self.queue_if_offline(stored, folder.id, &uids, change) {
                tracing::warn!(folder = folder.path, "could not store flags: {e}");
                result = Err(e);
            }
        }
        result
    }

    pub async fn set_flagged(&self, id: MessageId, flagged: bool) -> Result<()> {
        self.set_flag(id, Flag::Flagged, flagged, |db| db.set_flagged(id, flagged))
            .await
    }

    /// Flags the message a reply was sent to as `\Answered`, best effort.
    async fn mark_answered(&self, account: AccountId, message_id: &str) {
        let ids = match self
            .db
            .lock()
            .unwrap()
            .ids_by_message_id(account, message_id)
        {
            Ok(ids) => ids,
            Err(e) => {
                tracing::warn!("could not find the replied message: {e}");
                return;
            }
        };
        for id in ids {
            let result = self
                .set_flag(id, Flag::Answered, true, |db| db.set_answered(id, true))
                .await;
            if let Err(e) = result {
                tracing::warn!("could not mark the message replied: {e}");
            }
        }
    }

    /// Updates the cache first so the UI responds at once, then the server.
    async fn set_flag(
        &self,
        id: MessageId,
        flag: Flag,
        on: bool,
        local: impl FnOnce(&Db) -> Result<()>,
    ) -> Result<()> {
        local(&self.db.lock().unwrap())?;
        let (account, folder, uid) = self.locate(id)?;
        self.emit(Event::MailboxChanged(account.id));
        let result = async {
            let mut session = self.session(&account).await?;
            let result = session.set_flag(&folder.path, &[uid], flag, on).await;
            self.release(account.id, session, &result);
            result
        }
        .await;
        let change = PendingChange::Flag {
            flag: flag.into(),
            on,
        };
        self.queue_if_offline(result, folder.id, &[uid], change)
            .map(|_| ())
    }

    /// Deletes a folder (a label, on Gmail) on the server and forgets it.
    /// Inbox, Sent, Drafts, Trash, Junk and Archive cannot be deleted.
    pub async fn delete_folder(&self, folder: FolderId) -> Result<()> {
        let folder = self.db.lock().unwrap().folder(folder)?;
        if folder.role.is_some() {
            return Err(Error::Message(format!(
                "{} is a system folder and cannot be deleted",
                folder.name
            )));
        }
        let account = self.db.lock().unwrap().account(folder.account_id)?;
        // Gmail removes a label from every message before answering, which
        // can take minutes: a session of its own, with a long silence limit.
        let credential = self.credential(&account).await?;
        let deleted = async {
            let mut session =
                Connection::connect_with(&account.config, &credential, Some(DELETE_FOLDER_TIMEOUT))
                    .await?;
            session.delete_folder(&folder.path).await?;
            session.logout().await;
            Ok::<_, Error>(())
        }
        .await;
        // Whatever the answer (or none), the folder list says what happened:
        // a timed-out delete may have gone through, and a folder that is
        // already gone needs no deleting.
        let mut session = self.session(&account).await?;
        let listed = session.list_folders().await;
        self.release(account.id, session, &listed);
        let remote = listed?;
        let gone = !remote.iter().any(|(path, _, _)| *path == folder.path);
        self.db
            .lock()
            .unwrap()
            .replace_folders(account.id, &remote)?;
        match deleted {
            Err(e) if !gone => return Err(e),
            Err(e) => tracing::info!(path = folder.path, "folder is gone despite: {e}"),
            Ok(()) => {}
        }
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Moves messages; they may come from different folders and accounts.
    /// Offline, the messages leave their folder at once and the move is
    /// made on the server at the next sync.
    pub async fn move_messages(&self, ids: &[MessageId], dest: Destination) -> Result<()> {
        for ((account, folder), uids) in self.group(ids)? {
            let (account, folder) = self.account_folder(account, folder)?;
            let result = async {
                let mut session = self.session(&account).await?;
                let result = self
                    .move_group(&mut session, &account, &folder, &uids, dest)
                    .await;
                self.release(account.id, session, &result);
                result
            }
            .await;
            self.queue_if_offline(result, folder.id, &uids, PendingChange::Move(dest.into()))?;
            self.forget(&folder, &uids)?;
            self.emit(Event::MailboxChanged(account.id));
        }
        Ok(())
    }

    /// Moves messages to Trash, or deletes them for good if they are
    /// already there or the account has no Trash.
    pub async fn delete_messages(&self, ids: &[MessageId]) -> Result<()> {
        for ((account, folder), uids) in self.group(ids)? {
            let (account, folder) = self.account_folder(account, folder)?;
            let result = async {
                let mut session = self.session(&account).await?;
                let result = self
                    .delete_group(&mut session, &account, &folder, &uids)
                    .await;
                self.release(account.id, session, &result);
                result
            }
            .await;
            self.queue_if_offline(result, folder.id, &uids, PendingChange::Delete)?;
            self.forget(&folder, &uids)?;
            self.emit(Event::MailboxChanged(account.id));
        }
        Ok(())
    }

    async fn delete_group(
        &self,
        session: &mut Connection,
        account: &Account,
        folder: &Folder,
        uids: &[u32],
    ) -> Result<()> {
        let trash = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(account.id, FolderRole::Trash)?;
        match trash {
            Some(trash) if trash.id != folder.id => {
                session.move_messages(&folder.path, uids, &trash.path).await
            }
            _ => session.delete_messages(&folder.path, uids).await,
        }
    }

    fn account_folder(&self, account: AccountId, folder: FolderId) -> Result<(Account, Folder)> {
        let db = self.db.lock().unwrap();
        Ok((db.account(account)?, db.folder(folder)?))
    }

    async fn move_group(
        &self,
        session: &mut Connection,
        account: &Account,
        folder: &Folder,
        uids: &[u32],
        dest: Destination,
    ) -> Result<()> {
        let role = match dest {
            Destination::Inbox => Some(FolderRole::Inbox),
            Destination::Archive => Some(FolderRole::Archive),
            Destination::Junk => Some(FolderRole::Junk),
            Destination::Trash => Some(FolderRole::Trash),
            Destination::Folder(_) => None,
        };
        let target = match (dest, role) {
            (Destination::Folder(id), _) => Some(self.db.lock().unwrap().folder(id)?),
            (_, Some(role)) => self.db.lock().unwrap().folder_by_role(account.id, role)?,
            _ => None,
        };
        let target = match target {
            Some(t) if t.account_id != account.id => {
                return Err(Error::NotFound("folder in this account"));
            }
            Some(t) => t.path,
            // Gmail archives by removing the Inbox label; the message stays in All Mail.
            None if dest == Destination::Archive && is_gmail(account) => {
                return session.delete_messages(&folder.path, uids).await;
            }
            // Archive and Junk are made when the server has neither.
            None if matches!(dest, Destination::Archive | Destination::Junk) => {
                let name = if dest == Destination::Archive {
                    "Archive"
                } else {
                    "Junk"
                };
                session.create_folder(name).await?;
                let remote = session.list_folders().await?;
                self.db
                    .lock()
                    .unwrap()
                    .replace_folders(account.id, &remote)?;
                name.to_owned()
            }
            None => return Err(Error::NotFound("destination folder")),
        };
        if target == folder.path {
            return Ok(());
        }
        session.move_messages(&folder.path, uids, &target).await
    }

    /// Groups message ids by (account, folder) with their UIDs.
    fn group(&self, ids: &[MessageId]) -> Result<BTreeMap<(AccountId, FolderId), Vec<u32>>> {
        let db = self.db.lock().unwrap();
        let mut groups: BTreeMap<_, Vec<u32>> = BTreeMap::new();
        for id in ids {
            let m = db.message(*id)?;
            groups
                .entry((m.account_id, m.folder_id))
                .or_default()
                .push(m.uid);
        }
        Ok(groups)
    }

    /// Drops moved or deleted messages from the cache.
    fn forget(&self, folder: &Folder, uids: &[u32]) -> Result<()> {
        let mut db = self.db.lock().unwrap();
        let ids: Vec<MessageId> = db
            .messages(folder.id, i32::MAX as usize)?
            .into_iter()
            .filter(|m| uids.contains(&m.uid))
            .map(|m| m.id)
            .collect();
        db.delete_messages(&ids)
    }

    fn locate(&self, id: MessageId) -> Result<(Account, Folder, u32)> {
        let db = self.db.lock().unwrap();
        let message = db.message(id)?;
        let folder = db.folder(message.folder_id)?;
        let account = db.account(folder.account_id)?;
        Ok((account, folder, message.uid))
    }

    /// Unsubscribes using the message's List-Unsubscribe method. Web-only
    /// links are returned for the caller to open in a browser.
    pub async fn unsubscribe(&self, id: MessageId) -> Result<Option<String>> {
        let body = self
            .cached_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        match body
            .unsubscribe
            .ok_or(Error::NotFound("unsubscribe link"))?
        {
            crate::models::Unsubscribe::OneClick(url) => {
                let http = crate::http::client()
                    .ok_or_else(|| Error::Tls("could not set up HTTPS".into()))?;
                let response = http
                    .post(&url)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body("List-Unsubscribe=One-Click")
                    .send()
                    .await
                    .map_err(|e| Error::Message(format!("unsubscribe request failed: {e}")))?;
                if !response.status().is_success() {
                    return Err(Error::Message(format!(
                        "unsubscribe was refused ({})",
                        response.status()
                    )));
                }
                tracing::info!("unsubscribed with one click");
                Ok(None)
            }
            crate::models::Unsubscribe::Mail(to) => {
                let account = self.db.lock().unwrap().message(id)?.account_id;
                let out = Outgoing {
                    to: vec![Address {
                        name: None,
                        email: to,
                    }],
                    subject: "unsubscribe".into(),
                    text: "unsubscribe".into(),
                    ..Default::default()
                };
                self.send(account, out).await?;
                tracing::info!("unsubscribed by email");
                Ok(None)
            }
            crate::models::Unsubscribe::Web(url) => Ok(Some(url)),
        }
    }

    /// Answers the meeting invitation in message `id`: an iTIP reply to its
    /// organizer from the account it arrived in (as the invited address,
    /// when the account has several). `subject` and `text` are the
    /// human-readable part, e.g. "Accepted: Design review".
    ///
    /// The meeting also goes into the account's calendar, when it has one
    /// over CalDAV (or leaves it, when declined): `true` when that happened.
    /// The answer counts as sent even when the calendar could not be
    /// changed.
    pub async fn respond_to_invite(
        &self,
        id: MessageId,
        status: crate::calendar::PartStat,
        subject: String,
        text: String,
    ) -> Result<bool> {
        let body = self
            .cached_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        let invite = body.invite.ok_or(Error::NotFound("invitation"))?;
        let organizer = invite
            .organizer
            .clone()
            .ok_or(Error::NotFound("meeting organizer"))?;
        let (account, _, _) = self.locate(id)?;
        let me = invite
            .attendee(std::slice::from_ref(&account.config.email))
            .map(|a| a.address.clone())
            .unwrap_or_else(|| Address {
                name: Some(account.config.name.clone()).filter(|n| !n.is_empty()),
                email: account.config.email.clone(),
            });
        let out = Outgoing {
            to: vec![organizer],
            subject,
            text,
            calendar: Some(invite.reply(&me, status)),
            ..Default::default()
        };
        self.send(account.id, out).await?;
        tracing::info!(status = status.as_ical(), "answered an invitation");
        let me = [me.email];
        match self.file_invite(&account, &invite, &me, status).await {
            Ok(filed) => Ok(filed),
            Err(e) => {
                tracing::info!("the answer is not in a calendar: {e}");
                Ok(false)
            }
        }
    }

    /// The account's calendars over CalDAV, signed in; `None` when its
    /// provider has none Postnova can use.
    async fn calendars(
        &self,
        account: &Account,
    ) -> Result<Option<(crate::dav::Dav, Vec<url::Url>)>> {
        let config = &account.config;
        let Some(start) = crate::dav::account_start(config, crate::dav::Service::CalDav) else {
            return Ok(None);
        };
        let start = start?;
        let credential = self.credential(account).await?;
        let dav = crate::dav::Dav::new(&config.username, &credential)?;
        let calendars = crate::caldav::calendars(&dav, &start)
            .await
            .map_err(|e| dav_denied(account, e))?;
        Ok(Some((dav, calendars)))
    }

    /// Adds, changes or deletes an event in one of the account's
    /// calendars. A change is refused (412) when the event changed on the
    /// server since it was read.
    pub async fn change_event(
        &self,
        account: AccountId,
        change: EventChange,
        wording: &InviteWording,
    ) -> Result<usize> {
        use crate::calendar::edit;
        let account = self.db.lock().unwrap().account(account)?;
        let config = &account.config;
        let credential = self.credential(&account).await?;
        let dav = crate::dav::Dav::new(&config.username, &credential)?;
        let now = chrono::Utc::now();
        let url = |calendar: &str| {
            url::Url::parse(calendar).map_err(|e| Error::Web(format!("calendar address: {e}")))
        };
        let found = |calendar: url::Url, uid: String| {
            let (dav, account) = (&dav, &account);
            async move {
                crate::caldav::find_event(dav, &[calendar], &uid)
                    .await
                    .map_err(|e| dav_denied(account, e))?
                    .ok_or(Error::NotFound("event"))
            }
        };
        let put = |stored: crate::caldav::Stored, ics: String| {
            let dav = &dav;
            async move {
                let mut headers: Vec<(&str, &str)> = Vec::new();
                if let Some(etag) = stored.etag.as_deref() {
                    headers.push(("If-Match", etag));
                }
                let body = Some(("text/calendar; charset=utf-8", ics));
                let (_, status, _) = dav.request_with("PUT", &stored.url, &headers, body).await?;
                if status.is_success() {
                    Ok(())
                } else {
                    Err(Error::Dav(status.as_u16()))
                }
            }
        };
        // The event before and after, for its guests.
        let (calendar, before, after) = match change {
            EventChange::Create { calendar, draft } => {
                let uid = edit::new_uid();
                let ics = edit::new_event(&uid, &draft, now);
                crate::caldav::put_event(&dav, &[url(&calendar)?], &uid, ics.clone())
                    .await
                    .map_err(|e| dav_denied(&account, e))?;
                (calendar, None, Some(ics))
            }
            EventChange::Edit {
                calendar,
                uid,
                occurrence,
                shown,
                scope,
                draft,
            } => {
                let stored = found(url(&calendar)?, uid.clone()).await?;
                let before = stored.data.clone();
                let ics = edit::edit(&stored.data, &uid, occurrence, &shown, scope, &draft, now)
                    .ok_or(Error::NotFound("event"))?;
                put(stored, ics.clone()).await?;
                (calendar, Some(before), Some(ics))
            }
            EventChange::Delete {
                calendar,
                uid,
                occurrence,
                scope,
            } => {
                let stored = found(url(&calendar)?, uid.clone()).await?;
                let before = stored.data.clone();
                let after = match (occurrence, scope) {
                    (Some(at), edit::Scope::One) => {
                        match edit::remove_occurrence(&stored.data, &uid, at, now) {
                            Some(ics) => {
                                put(stored, ics.clone()).await?;
                                Some(ics)
                            }
                            // Only this occurrence is in the calendar.
                            None => {
                                crate::caldav::delete(&dav, &stored).await?;
                                None
                            }
                        }
                    }
                    _ => {
                        crate::caldav::delete(&dav, &stored).await?;
                        None
                    }
                };
                (calendar, Some(before), after)
            }
        };
        tracing::info!(account = account.id, "event saved");
        let emailed = match self
            .tell_guests(
                &account,
                &dav,
                &calendar,
                before.as_deref(),
                after.as_deref(),
                wording,
            )
            .await
        {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!("guests not told: {e}");
                return Err(Error::Web(format!("{}: {e}", wording.not_sent)));
            }
        };
        Ok(emailed)
    }

    /// Emails the guests of a meeting the account's owner organizes:
    /// the invitation or update, and a cancellation to those no longer
    /// invited (or all, when it is gone). Nothing when the calendar's
    /// server sends them itself (RFC 6638 `calendar-auto-schedule`, and
    /// Google's). How many were emailed.
    async fn tell_guests(
        &self,
        account: &Account,
        dav: &crate::dav::Dav,
        calendar: &str,
        before: Option<&str>,
        after: Option<&str>,
        wording: &InviteWording,
    ) -> Result<usize> {
        use crate::calendar::{Invite, edit};
        let me = account.config.email.to_lowercase();
        let organized = |ics: &str| {
            Invite::parse(ics).filter(|e| {
                e.organizer
                    .as_ref()
                    .is_some_and(|o| o.email.to_lowercase() == me)
            })
        };
        let guests = |e: &Invite| -> Vec<Address> {
            e.attendees
                .iter()
                .map(|a| a.address.clone())
                .filter(|a| a.email.to_lowercase() != me)
                .collect()
        };
        let old = before.and_then(organized);
        let new = after.and_then(organized);
        let old_guests = old.as_ref().map(guests).unwrap_or_default();
        let new_guests = new.as_ref().map(guests).unwrap_or_default();
        if old_guests.is_empty() && new_guests.is_empty() {
            return Ok(0);
        }
        let url = url::Url::parse(calendar).map_err(|e| Error::Web(e.to_string()))?;
        let server_sends = url.host_str() == Some("apidata.googleusercontent.com")
            || dav
                .classes(&url)
                .await
                .is_ok_and(|c| c.contains("calendar-auto-schedule"));
        if server_sends {
            return Ok(0);
        }
        let summary = |e: &Invite| {
            let (start, end) = (e.start.as_ref(), e.end.as_ref());
            let local = |w: &crate::calendar::When| {
                crate::calendar::instant(w)
                    .with_timezone(&chrono::Local)
                    .format("%A, %B %-d, %Y %H:%M")
                    .to_string()
            };
            let mut text = e.summary.clone();
            if let Some(start) = start {
                text.push_str(&format!("\n{}", local(start)));
                if let Some(end) = end {
                    text.push_str(&format!(" – {}", local(end)));
                }
            }
            if let Some(place) = &e.location {
                text.push_str(&format!("\n{place}"));
            }
            text
        };
        let mut emailed = 0;
        // Those no longer invited, or everyone when the meeting is gone.
        let dropped: Vec<Address> = old_guests
            .iter()
            .filter(|g| {
                !new_guests
                    .iter()
                    .any(|n| n.email.eq_ignore_ascii_case(&g.email))
            })
            .cloned()
            .collect();
        if let (Some(old), Some(before), false) = (&old, before, dropped.is_empty()) {
            let out = Outgoing {
                to: dropped.clone(),
                subject: format!("{}: {}", wording.cancelled, old.summary),
                text: summary(old),
                calendar: Some(edit::itip(before, "CANCEL")),
                ..Default::default()
            };
            self.send(account.id, out).await?;
            emailed += dropped.len();
        }
        if let (Some(new), Some(after), false) = (&new, after, new_guests.is_empty()) {
            let prefix = if old.is_some() {
                &wording.updated
            } else {
                &wording.invitation
            };
            let out = Outgoing {
                to: new_guests.clone(),
                subject: format!("{prefix}: {}", new.summary),
                text: summary(new),
                calendar: Some(edit::itip(after, "REQUEST")),
                ..Default::default()
            };
            self.send(account.id, out).await?;
            emailed += new_guests.len();
        }
        tracing::info!(account = account.id, emailed, "guests told");
        Ok(emailed)
    }

    /// Every account's calendars, and their events between `from` and `to`
    /// (earliest first), for the calendar view. Accounts whose calendars
    /// cannot be reached are left out; `Err` only when none could be read.
    pub async fn calendar_range(
        &self,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> Result<(
        Vec<crate::caldav::AccountCalendar>,
        Vec<crate::caldav::AgendaItem>,
    )> {
        let mut calendars = Vec::new();
        let mut items = Vec::new();
        let mut read = 0;
        let mut last_error = None;
        for account in self.accounts()? {
            let found = async {
                let config = &account.config;
                let Some(start) = crate::dav::account_start(config, crate::dav::Service::CalDav)
                else {
                    return Ok(None);
                };
                let start = start?;
                let credential = self.credential(&account).await?;
                let dav = crate::dav::Dav::new(&config.username, &credential)?;
                let mut list = crate::caldav::calendar_list(&dav, &start)
                    .await
                    .map_err(|e| dav_denied(&account, e))?;
                // Google's CalDAV lists only the account's own calendar.
                if let Credential::Token(token) = &credential
                    && config.auth == crate::config::Auth::Google
                {
                    match crate::google_calendar::calendars(token).await {
                        Ok(all) if !all.is_empty() => list = all,
                        Ok(_) => {}
                        Err(e) => {
                            tracing::info!(account = account.id, "only the own calendar: {e}");
                        }
                    }
                }
                let urls: Vec<url::Url> = list.iter().map(|c| c.url.clone()).collect();
                let events =
                    crate::caldav::events_between(&dav, account.id, &urls, from, to).await?;
                Ok::<_, Error>(Some((list, events)))
            };
            match found.await {
                Ok(Some((list, events))) => {
                    read += 1;
                    calendars.extend(list.into_iter().map(|c| crate::caldav::AccountCalendar {
                        account: account.id,
                        id: c.url.to_string(),
                        name: c.name,
                        color: c.color,
                        writable: c.writable,
                    }));
                    items.extend(events);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::info!(account = account.id, "no calendar: {e}");
                    last_error = Some(e);
                }
            }
        }
        if read == 0
            && let Some(e) = last_error
        {
            return Err(e);
        }
        items.sort_by_key(|i| (i.span().0, i.summary.clone()));
        Ok((calendars, items))
    }

    /// The events between `from` and `to` in every account's calendars,
    /// earliest first. Accounts whose calendars cannot be reached are
    /// left out; `Err` only when none could be read.
    pub async fn agenda(
        &self,
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<crate::caldav::AgendaItem>> {
        let mut items = Vec::new();
        let mut read = 0;
        let mut last_error = None;
        for account in self.accounts()? {
            let found = async {
                let Some((dav, calendars)) = self.calendars(&account).await? else {
                    return Ok(None);
                };
                crate::caldav::events_between(&dav, account.id, &calendars, from, to)
                    .await
                    .map(Some)
            };
            match found.await {
                Ok(Some(found)) => {
                    read += 1;
                    items.extend(found);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::info!(account = account.id, "no calendar: {e}");
                    last_error = Some(e);
                }
            }
        }
        if read == 0
            && let Some(e) = last_error
        {
            return Err(e);
        }
        items.sort_by_key(|i| (i.span().0, i.summary.clone()));
        Ok(items)
    }

    /// Takes a cancelled meeting (the cancellation in message `id`) out of
    /// the account's calendar. Only a cancellation from the meeting's own
    /// organizer does. `true` when it was there and is gone.
    pub async fn remove_cancelled_meeting(&self, id: MessageId) -> Result<bool> {
        let body = self
            .cached_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        let invite = body.invite.ok_or(Error::NotFound("invitation"))?;
        if invite.method != crate::calendar::Method::Cancel {
            return Err(Error::Message("this meeting was not cancelled".into()));
        }
        let (account, _, _) = self.locate(id)?;
        let Some((dav, calendars)) = self.calendars(&account).await? else {
            return Ok(false);
        };
        let Some(stored) = crate::caldav::find_event(&dav, &calendars, &invite.uid).await? else {
            return Ok(false);
        };
        let organizer = |i: &crate::calendar::Invite| {
            i.organizer.as_ref().map(|o| o.email.to_ascii_lowercase())
        };
        let theirs = crate::calendar::Invite::parse(&stored.data);
        if theirs.as_ref().and_then(organizer) != organizer(&invite) {
            return Err(Error::Message(
                "the cancellation is not from the meeting's organizer".into(),
            ));
        }
        crate::caldav::delete(&dav, &stored).await?;
        tracing::info!("cancelled meeting taken out of the calendar");
        Ok(true)
    }

    /// Puts an answered meeting into the account's calendar (CalDAV), with
    /// the answer, or takes it out when declined. `true` when the calendar
    /// changed.
    async fn file_invite(
        &self,
        account: &Account,
        invite: &crate::calendar::Invite,
        me: &[String],
        status: crate::calendar::PartStat,
    ) -> Result<bool> {
        let Some((dav, calendars)) = self.calendars(account).await? else {
            return Ok(false);
        };
        if status == crate::calendar::PartStat::Declined {
            return crate::caldav::remove_event(&dav, &calendars, &invite.uid).await;
        }
        let Some(event) = invite.calendar_object(me, status) else {
            return Ok(false);
        };
        crate::caldav::put_event(&dav, &calendars, &invite.uid, event).await?;
        tracing::info!(status = status.as_ical(), "meeting put in the calendar");
        Ok(true)
    }

    /// Saves a draft to the account's Drafts folder, replacing the previous
    /// save with the same `draft_id`.
    pub async fn save_draft(
        &self,
        account: AccountId,
        out: &Outgoing,
        draft_id: &str,
    ) -> Result<()> {
        let account = self.db.lock().unwrap().account(account)?;
        let drafts = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(account.id, FolderRole::Drafts)?
            .ok_or(Error::NotFound("Drafts folder"))?;
        let message = smtp::build_draft(&account.config, out, draft_id)?;
        let started = Instant::now();
        let mut session = self.session(&account).await?;
        let result = async {
            self.remove_saved_draft(&mut session, &drafts, draft_id)
                .await?;
            session
                .save_draft(&drafts.path, &message.formatted())
                .await?;
            self.resync_drafts(&mut session, account.id, &drafts).await
        }
        .await;
        self.release(account.id, session, &result);
        result?;
        tracing::info!(
            account = account.id,
            ms = started.elapsed().as_millis() as u64,
            "draft saved"
        );
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Deletes the earlier saves of a draft: by the UIDs already known
    /// here (no search on the server), else by searching for its
    /// Message-ID.
    async fn remove_saved_draft(
        &self,
        session: &mut Connection,
        drafts: &Folder,
        draft_id: &str,
    ) -> Result<()> {
        let known = self
            .db
            .lock()
            .unwrap()
            .uids_with_message_id(drafts.id, draft_id)?;
        if known.is_empty() {
            session.delete_by_message_id(&drafts.path, draft_id).await?;
        } else {
            session.delete_messages(&drafts.path, &known).await?;
        }
        Ok(())
    }

    /// Reads Drafts again after a change, recording its state so the next
    /// sync need not go through it again.
    async fn resync_drafts(
        &self,
        session: &mut Connection,
        account: AccountId,
        drafts: &Folder,
    ) -> Result<()> {
        let condstore = self.has_condstore(account, session).await;
        self.full_sync(session, account, drafts, condstore).await
    }

    /// Removes a saved draft.
    pub async fn delete_draft(&self, account: AccountId, draft_id: &str) -> Result<()> {
        let account = self.db.lock().unwrap().account(account)?;
        let Some(drafts) = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(account.id, FolderRole::Drafts)?
        else {
            return Ok(());
        };
        let mut session = self.session(&account).await?;
        let result = async {
            self.remove_saved_draft(&mut session, &drafts, draft_id)
                .await?;
            self.resync_drafts(&mut session, account.id, &drafts).await
        }
        .await;
        self.release(account.id, session, &result);
        result?;
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Sends a message and files a copy in the Sent folder.
    pub async fn send(&self, account: AccountId, out: Outgoing) -> Result<()> {
        let account = self.db.lock().unwrap().account(account)?;
        let credential = self.credential(&account).await?;
        // Building runs GnuPG (signing and encrypting may wait for the
        // user's passphrase; the Autocrypt header needs the user's key):
        // off the async threads.
        let message = {
            let config = account.config.clone();
            let out = out.clone();
            tokio::task::spawn_blocking(move || smtp::build(&config, &out))
                .await
                .map_err(|e| Error::Message(e.to_string()))??
        };
        tracing::info!(
            account = account.id,
            recipients = out.to.len() + out.cc.len() + out.bcc.len(),
            "sending message"
        );
        smtp::send(&account.config, &credential, &message).await?;
        if let Some(original) = &out.in_reply_to {
            self.mark_answered(account.id, original).await;
        }
        if let Some(draft) = &out.draft_id
            && let Err(e) = self.delete_draft(account.id, draft).await
        {
            tracing::warn!("sent, but the draft was not removed: {e}");
        }

        // Gmail files sent mail itself; elsewhere the client must.
        if account.config.smtp.host.ends_with("gmail.com") {
            return Ok(());
        }
        let sent = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(account.id, FolderRole::Sent)?;
        if let Some(sent) = sent {
            let result = async {
                let mut session = self.session(&account).await?;
                let result = session.append(&sent.path, &message.formatted()).await;
                self.release(account.id, session, &result);
                result
            }
            .await;
            if let Err(e) = result {
                tracing::warn!("sent, but could not save to Sent: {e}");
            }
        }
        Ok(())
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

    #[test]
    fn nothing_of_a_removed_account_carries_over_to_the_next() {
        let secrets = Arc::new(MemoryStore::default());
        let service = MailService::with_db(Db::in_memory().unwrap(), secrets.clone());
        let config = crate::config::guess_config("Me", "me@example.org");
        let account = service.db.lock().unwrap().insert_account(&config).unwrap();
        secrets.set(account.id, "secret").unwrap();
        service
            .contacts_synced
            .lock()
            .unwrap()
            .insert(account.id, Instant::now());
        service.condstore.lock().unwrap().insert(account.id, true);
        service.server_filters.lock().unwrap().insert(account.id);
        service.filters_checked.lock().unwrap().insert(account.id);
        service.remove_account(account.id).unwrap();
        // Added again, it gets the same id: its contacts sync at once.
        let again = service.db.lock().unwrap().insert_account(&config).unwrap();
        assert_eq!(again.id, account.id);
        assert!(service.contacts_synced.lock().unwrap().is_empty());
        assert!(service.condstore.lock().unwrap().is_empty());
        assert!(service.server_filters.lock().unwrap().is_empty());
        assert!(service.filters_checked.lock().unwrap().is_empty());
    }
}
