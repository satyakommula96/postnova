// SPDX-License-Identifier: GPL-3.0-only

//! Adding, changing and removing accounts.

use super::*;

impl MailService {
    /// Checks the IMAP login, then saves the account and its password.
    pub async fn add_account(&self, config: AccountConfig, password: String) -> Result<Account> {
        let credential = Credential::Password(password.clone());
        Connection::connect(&config, &credential)
            .await?
            .logout()
            .await;

        let account = locked(&self.db).insert_account(&config)?;
        tracing::info!(
            account = account.id,
            host = config.imap.host,
            "account added"
        );
        if let Err(e) = self.secrets.set(account.id, &password) {
            locked(&self.db).delete_account(account.id)?;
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
        let current = locked(&self.db).account(id)?;
        config.auth = current.config.auth.clone();
        config.sieve = current.config.sieve.clone();
        config.signature = current.config.signature.clone();
        config.aliases = current.config.aliases.clone();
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
            let db = locked(&self.db);
            db.update_account_config(id, &config)?;
            db.set_account_color(id, color)?;
        }
        if login_changed {
            self.unwatch(id);
            locked(&self.pool).remove(&id);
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
        let account = locked(&self.db).account(id)?;
        let provider = account.config.auth.provider().map_err(Error::Auth)?;
        let tokens = crate::oauth::sign_in(&provider, &account.config.email, open_browser).await?;
        let credential = Credential::Token(tokens.access_token.clone());
        Connection::connect(&account.config, &credential)
            .await?
            .logout()
            .await;
        self.secrets.set(id, &tokens.to_secret())?;
        self.unwatch(id);
        locked(&self.pool).remove(&id);
        self.watch(id);
        tracing::info!(account = id, provider = provider.name, "signed in again");
        self.emit(Event::MailboxChanged(id));
        Ok(account)
    }

    pub fn set_signature(&self, id: AccountId, signature: &str) -> Result<()> {
        let db = locked(&self.db);
        let mut account = db.account(id)?;
        account.config.signature = signature.trim_end().to_owned();
        db.update_account_config(id, &account.config)?;
        drop(db);
        self.emit(Event::MailboxChanged(id));
        Ok(())
    }

    /// Sets the other addresses the account sends from. Its own, and any
    /// given twice, are left out.
    pub fn set_aliases(&self, id: AccountId, aliases: &[Address]) -> Result<()> {
        let db = locked(&self.db);
        let mut account = db.account(id)?;
        account.config.aliases.clear();
        for alias in aliases {
            if !account.config.owns(&alias.email) {
                account.config.aliases.push(alias.clone());
            }
        }
        db.update_account_config(id, &account.config)?;
        drop(db);
        self.emit(Event::MailboxChanged(id));
        Ok(())
    }

    /// Sets or clears (`None`) a folder's or label's colour.
    pub fn set_folder_color(&self, id: FolderId, color: Option<[u8; 3]>) -> Result<()> {
        let db = locked(&self.db);
        db.set_folder_color(id, color)?;
        let account = db.folder(id)?.account_id;
        drop(db);
        self.emit(Event::MailboxChanged(account));
        Ok(())
    }

    /// Makes these folders the favourites, in this order, and no others.
    pub fn set_favourites(&self, ids: &[FolderId]) -> Result<()> {
        locked(&self.db).set_favourites(ids)
    }

    pub fn remove_account(&self, id: AccountId) -> Result<()> {
        self.unwatch(id);
        locked(&self.pool).remove(&id);
        locked(&self.places).remove(&id);
        // A later account can get the same id: nothing of this one's may
        // carry over (its contacts would wait out this one's half hour).
        locked(&self.condstore).remove(&id);
        locked(&self.contacts_synced).remove(&id);
        locked(&self.server_filters).remove(&id);
        locked(&self.filters_checked).remove(&id);
        locked(&self.no_dav).retain(|(account, _)| *account != id);
        self.secrets.delete(id)?;
        locked(&self.db).delete_account(id)?;
        self.emit(Event::MailboxChanged(id));
        Ok(())
    }

    /// A logged-in session: reused from the pool when one is alive,
    /// otherwise a new login. Give it back with [`Self::release`].
    pub(super) async fn session(&self, account: &Account) -> Result<Connection> {
        loop {
            let pooled = locked(&self.pool).get_mut(&account.id).and_then(Vec::pop);
            let Some((mut session, last_used)) = pooled else {
                break;
            };
            // A clock set back counts as long idle: checked, not trusted.
            let idle = last_used.elapsed().unwrap_or(Duration::MAX);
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
        let places = locked(&self.places)
            .entry(account.id)
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS)))
            .clone();
        let place = match tokio::time::timeout(CONNECTION_WAIT, places.acquire_owned()).await {
            Ok(place) => place.ok(),
            Err(_) => {
                tracing::info!(account = account.id, "no free connection: opening one more");
                None
            }
        };
        let credential = self.credential(account).await?;
        Ok(Connection::connect(&account.config, &credential)
            .await?
            .counted(place))
    }

    /// The account's password or tokens from the keyring, asked for again
    /// after a moment while the keyring does not answer: after a suspend it
    /// may be restarting.
    async fn stored_secret(&self, id: AccountId) -> Result<String> {
        let mut waits = KEYRING_RETRIES.iter();
        loop {
            match self.secrets.get(id) {
                Err(Error::KeyringUnavailable) => {
                    let Some(&wait) = waits.next() else {
                        return Err(Error::KeyringUnavailable);
                    };
                    tracing::info!(account = id, "the keyring did not answer: asking again");
                    tokio::time::sleep(wait).await;
                }
                result => return result,
            }
        }
    }

    /// The password, or a fresh OAuth access token (refreshed and saved
    /// when close to expiry).
    pub(super) async fn credential(&self, account: &Account) -> Result<Credential> {
        if !account.config.auth.is_oauth() {
            return Ok(Credential::Password(self.stored_secret(account.id).await?));
        }
        let _refreshing = self.refresh_lock.lock().await;
        let tokens = crate::oauth::Tokens::from_secret(&self.stored_secret(account.id).await?)?;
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
        let taken = locked(&self.db)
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

        let account = locked(&self.db).insert_account(&config)?;
        tracing::info!(
            account = account.id,
            host = config.imap.host,
            provider,
            "account added"
        );
        if let Err(e) = self.secrets.set(account.id, &tokens.to_secret()) {
            locked(&self.db).delete_account(account.id)?;
            return Err(e);
        }
        self.emit(Event::MailboxChanged(account.id));
        self.watch(account.id);
        Ok(account)
    }

    /// Does `work` on one of the account's sessions. When the server cannot
    /// do it just now, it is tried once more on a new connection: the old
    /// ones tend to give the same answer. `work` gives the session back with
    /// its result.
    pub(super) async fn on_server<T, F>(
        &self,
        account: &Account,
        work: impl Fn(Connection) -> F,
    ) -> Result<T>
    where
        F: Future<Output = (Connection, Result<T>)>,
    {
        let mut again = true;
        loop {
            let session = self.session(account).await?;
            let (session, result) = work(session).await;
            self.release(account.id, session, &result);
            match result {
                Err(e) if again && e.is_temporary() => {
                    again = false;
                    self.before_retry(account.id, &e).await;
                }
                result => return result,
            }
        }
    }

    /// Drops the account's spare sessions and waits a moment.
    pub(super) async fn before_retry(&self, id: AccountId, e: &Error) {
        tracing::info!(account = id, "trying again on a new connection: {e}");
        // The spare ones too: the server may want fewer.
        locked(&self.pool).remove(&id);
        let wait = if matches!(e, Error::TooManyConnections) {
            BUSY_RETRY_AFTER
        } else {
            RETRY_AFTER
        };
        tokio::time::sleep(wait).await;
    }

    /// Returns a session to the pool. Sessions that saw a network or protocol
    /// failure are dropped instead, since their state is unknown; so are
    /// those the server could not serve, as Gmail keeps failing on them.
    pub(super) fn release<T>(&self, account: AccountId, session: Connection, result: &Result<T>) {
        let healthy = match result {
            Ok(_) => true,
            Err(e) if e.is_temporary() => false,
            Err(Error::Imap(
                async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_),
            )) => true,
            Err(Error::NotFound(_) | Error::Db(_)) => true,
            Err(_) => false,
        };
        if !healthy {
            return;
        }
        let mut pool = locked(&self.pool);
        let sessions = pool.entry(account).or_default();
        if sessions.len() < POOL_SIZE {
            sessions.push((session, std::time::SystemTime::now()));
        }
    }
}
