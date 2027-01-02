// SPDX-License-Identifier: GPL-3.0-only

//! Reads from the local cache: accounts, folders, lists, search, contacts.

use super::*;

impl MailService {
    pub fn accounts(&self) -> Result<Vec<Account>> {
        locked(&self.reads).accounts()
    }

    pub fn folders(&self, account: AccountId) -> Result<Vec<Folder>> {
        locked(&self.reads).folders(account)
    }

    pub fn message(&self, id: MessageId) -> Result<MessageSummary> {
        locked(&self.reads).message(id)
    }

    pub fn messages(&self, folder: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).messages(folder, limit)
    }

    pub fn unified_inbox(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).unified_inbox(limit)
    }

    /// Conversations in a folder (one entry each, newest first).
    pub fn threads(&self, folder: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).threads(folder, limit)
    }

    /// Conversations in every inbox.
    pub fn unified_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).unified_threads(limit)
    }

    /// Conversations in the folders with `role`, across all accounts.
    pub fn role_threads(&self, role: FolderRole, limit: usize) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).role_threads(role, limit)
    }

    /// Flagged conversations across all accounts.
    pub fn starred_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).starred_threads(limit)
    }

    pub fn starred_count(&self) -> Result<u32> {
        locked(&self.reads).starred_count()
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
        let account = locked(&self.db).account(id)?;
        let config = &account.config;
        let service = crate::dav::Service::CardDav;
        if self.dav_known_absent(&account, service) {
            return Ok(0);
        }
        let Some(start) = crate::dav::account_start(config, service) else {
            return Ok(0);
        };
        let start = start?;
        let credential = self.credential(&account).await?;
        let dav = crate::dav::Dav::new(&config.username, &credential)?;
        let books = match crate::carddav::address_books(&dav, &start).await {
            Ok(books) => books,
            Err(e) => {
                self.dav_absent_at_guess(&account, service, dav_denied(&account, e))?;
                return Ok(0);
            }
        };
        let mut changed = 0;
        for book in &books {
            let path = book.path().to_owned();
            let token = locked(&self.db).book_token(id, &path)?;
            let db = self.db.clone();
            let changes = crate::carddav::sync(&dav, book, token.as_deref(), |href| {
                locked(&db).card_etag(id, href).ok().flatten()
            })
            .await?;
            changed += changes.cards.len() + changes.removed.len();
            locked(&self.db).apply_book_changes(id, &path, &changes)?;
        }
        let paths: Vec<String> = books.iter().map(|b| b.path().to_owned()).collect();
        locked(&self.db).retain_books(id, &paths)?;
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
    pub(super) fn sync_contacts_now_and_then(&self, id: AccountId) {
        const EVERY: Duration = Duration::from_secs(30 * 60);
        {
            let mut synced = locked(&self.contacts_synced);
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
        let account = locked(&self.db).account(id)?;
        if account.config.auth != crate::config::Auth::Google {
            return Ok(0);
        }
        let Credential::Token(token) = self.credential(&account).await? else {
            return Ok(0);
        };
        let people = crate::directory::people_with_photos(&token).await?;
        let saved = locked(&self.db).directory_photo_urls(id)?;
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
        locked(&self.db).apply_directory_photos(id, &fresh, &keep)?;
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
        locked(&self.reads).book_contacts()
    }

    /// The photo on an address-book card for this address (image file
    /// bytes), if there is one.
    pub fn contact_photo(&self, email: &str) -> Result<Option<Vec<u8>>> {
        locked(&self.reads).contact_photo(email)
    }

    /// Address suggestions for the composer.
    pub fn contacts(&self, query: &str, limit: usize) -> Result<Vec<Address>> {
        locked(&self.reads).contacts(query, limit)
    }

    /// Local search across all accounts (see [`Db::search`]).
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).search(query, limit)
    }

    /// The message each message of a conversation replies to, within it
    /// (see [`crate::db::Db::reply_parents`]).
    pub fn reply_parents(
        &self,
        conversation: &[MessageSummary],
    ) -> Result<std::collections::HashMap<MessageId, MessageId>> {
        locked(&self.reads).reply_parents(conversation)
    }

    /// All messages of a conversation, oldest first.
    pub fn conversation(&self, id: MessageId) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).conversation(id)
    }

    /// An attachment's (file name, MIME type, bytes), from the cached message.
    /// Hides a conversation's newest message until `until`, on this
    /// computer only (the server and other mail apps are not told).
    pub fn snooze(&self, id: MessageId, until: chrono::DateTime<chrono::Utc>) -> Result<()> {
        let account = self.account_of(id)?;
        locked(&self.db).snooze(id, until)?;
        self.emit(Event::MailboxChanged(account));
        Ok(())
    }

    pub fn unsnooze(&self, id: MessageId) -> Result<()> {
        let account = self.account_of(id)?;
        locked(&self.db).unsnooze(id)?;
        self.emit(Event::MailboxChanged(account));
        Ok(())
    }

    /// Messages snoozed and not yet back, soonest first.
    pub fn snoozed(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        locked(&self.reads).snoozed(limit)
    }

    pub fn snoozed_count(&self) -> Result<u32> {
        locked(&self.reads).snoozed_count()
    }

    /// Snoozed messages that have come back since last asked.
    pub fn take_returned(&self) -> Result<Vec<MessageSummary>> {
        // Asked every so often, and mostly there are none.
        if !locked(&self.reads).any_returned()? {
            return Ok(Vec::new());
        }
        locked(&self.db).take_returned()
    }

    fn account_of(&self, id: MessageId) -> Result<AccountId> {
        let db = locked(&self.db);
        let folder = db.message(id)?.folder_id;
        Ok(db.folder(folder)?.account_id)
    }

    /// Blocks a sender (`pattern`: an address or `@domain`): their mail
    /// in the inboxes goes to Junk now, and new mail from them as it
    /// arrives. Returns how many messages were moved.
    pub async fn block_sender(&self, pattern: &str) -> Result<usize> {
        let ids: Vec<MessageId> = {
            let db = locked(&self.db);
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

    /// Writes the blocked senders and the rules into each account's
    /// server-side filter (a Sieve script), so the server sorts new mail
    /// even while Postnova is closed. The app does it for accounts whose
    /// server has no filters, or runs a script of the user's. Returns what
    /// became of it, account by account.
    pub async fn sync_filters(&self) -> Vec<(AccountId, Result<crate::sieve::Installed>)> {
        let accounts = locked(&self.db).accounts().unwrap_or_default();
        let mut results = Vec::new();
        for account in accounts {
            locked(&self.filters_checked).insert(account.id);
            results.push((account.id, self.sync_filter(&account).await));
        }
        results
    }

    /// Once a run, brings the account's server filter up to date (it may
    /// have been changed elsewhere), in the background.
    pub(super) fn check_filter(&self, account: &Account) {
        if !locked(&self.filters_checked).insert(account.id) {
            return;
        }
        {
            let db = locked(&self.db);
            let rules = db.rules().unwrap_or_default();
            if db.blocked_senders().unwrap_or_default().is_empty()
                && !rules.iter().any(|r| r.account_id == account.id)
            {
                return;
            }
        }
        let service = self.clone();
        let account = account.clone();
        tokio::spawn(async move { service.sync_filter(&account).await });
    }

    /// Writes one account's filter, and notes whether its server now sorts
    /// the mail.
    async fn sync_filter(&self, account: &Account) -> Result<crate::sieve::Installed> {
        let result = self.install_filter(account).await;
        match &result {
            Ok(installed) => {
                tracing::info!(account = account.id, ?installed, "server filter saved");
            }
            Err(e) => tracing::info!(account = account.id, "no server filter: {e}"),
        }
        self.set_server_filter(
            account.id,
            matches!(result, Ok(crate::sieve::Installed::Active)),
        );
        result
    }

    fn set_server_filter(&self, account: AccountId, active: bool) {
        if active {
            locked(&self.server_filters).insert(account);
        } else {
            locked(&self.server_filters).remove(&account);
        }
        // Remembered: mail is there before the server is asked next time.
        if let Err(e) = locked(&self.db).set_server_filter(account, active) {
            tracing::warn!("could not note a server filter: {e}");
        }
    }

    /// No server has the latest filter: the app sorts the mail until it is
    /// saved there.
    pub(super) fn forget_server_filters(&self) {
        let active: Vec<AccountId> = locked(&self.server_filters).iter().copied().collect();
        for account in active {
            self.set_server_filter(account, false);
        }
    }

    async fn install_filter(&self, account: &Account) -> Result<crate::sieve::Installed> {
        use crate::imap::decode_utf7;
        use crate::sieve::Installed;
        // The big providers offer no ManageSieve; no need to ask.
        if account.config.sieve.is_none()
            && crate::config::preset_for_email(&account.config.email)
                .is_some_and(|p| p.label != "Mailbox.org")
        {
            return Err(Error::Message("the provider has no server filters".into()));
        }
        let credential = self.credential(account).await?;
        // Sieve has folder names in UTF-8, IMAP in its own encoding.
        let (blocked, junk, rules) = {
            let db = locked(&self.db);
            let junk = db
                .folder_by_role(account.id, FolderRole::Junk)?
                .map_or_else(|| "Junk".to_owned(), |f| decode_utf7(&f.path));
            let mut rules = Vec::new();
            for rule in db.rules()? {
                if rule.account_id != account.id || !rule.works() {
                    continue;
                }
                let folder = match rule.folder {
                    Some(id) => Some(decode_utf7(&db.folder(id)?.path)),
                    None => None,
                };
                rules.push(crate::sieve::ScriptRule {
                    field: rule.field,
                    text: rule.text,
                    folder,
                    mark_read: rule.mark_read,
                    star: rule.star,
                });
            }
            (db.blocked_senders()?, junk, rules)
        };
        let needs_flags = rules.iter().any(|r| r.mark_read || r.star);
        let mut complete = true;
        let installed = crate::sieve::install(&account.config, &credential, |known| {
            complete = known.flags || !needs_flags;
            // All the rules or none: with some of them, the server would
            // move mail the app then could not mark.
            let rules = if complete { rules.as_slice() } else { &[] };
            crate::sieve::script(&blocked, rules, &junk, known)
        })
        .await?;
        Ok(match installed {
            Installed::Active if !complete => Installed::Partial,
            other => other,
        })
    }

    /// Lets a blocked sender's mail into the inbox again (what went to
    /// Junk stays there).
    pub fn unblock_sender(&self, pattern: &str) -> Result<()> {
        locked(&self.db).unblock_sender(pattern)
    }

    pub fn blocked_senders(&self) -> Result<Vec<String>> {
        locked(&self.reads).blocked_senders()
    }

    /// Finds public keys for `emails` and imports them: first a key the
    /// address announced in mail it sent (Autocrypt), then its domain's
    /// Web Key Directory (asked once per run). Blocking (runs GnuPG):
    /// call off the UI thread. Returns the addresses a key was found for.
    pub fn find_keys(&self, gpg: &crate::crypto::Gpg, emails: &[String]) -> Vec<String> {
        let mut found = Vec::new();
        for email in emails {
            let email = email.trim().to_ascii_lowercase();
            let announced = locked(&self.db).autocrypt_key(&email).ok().flatten();
            if announced.is_some_and(|key| gpg.import_announced(&key, &email)) {
                tracing::info!("key found with Autocrypt");
                found.push(email);
                continue;
            }
            if !locked(&self.wkd_tried).insert(email.clone()) {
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
        let raw = locked(&self.reads)
            .raw_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        parse::attachment(&raw, index).ok_or(Error::NotFound("attachment"))
    }

    /// The message exactly as received (RFC 5322), downloaded first when
    /// it is not cached yet.
    pub async fn raw_message(&self, id: MessageId) -> Result<Vec<u8>> {
        if let Some(raw) = locked(&self.db).raw_body(id)? {
            return Ok(raw);
        }
        self.body(id).await?;
        locked(&self.db)
            .raw_body(id)?
            .ok_or(Error::NotFound("downloaded message"))
    }

    /// The parsed body if it is already cached.
    pub fn cached_body(&self, id: MessageId) -> Result<Option<MessageBody>> {
        Ok(locked(&self.reads)
            .raw_body(id)?
            .map(|raw| parse::body(id, &raw)))
    }

    /// Checks the signature of and/or decrypts a signed or encrypted
    /// message (may ask for the passphrase). The opened body is not stored.
    pub async fn unlock(&self, id: MessageId) -> Result<crate::crypto::Unlocked> {
        let raw = locked(&self.db)
            .raw_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        tokio::task::spawn_blocking(move || {
            crate::crypto::unlock(&crate::crypto::Gpg::default(), id, &raw)
        })
        .await
        .map_err(|e| Error::Message(e.to_string()))?
    }
}
