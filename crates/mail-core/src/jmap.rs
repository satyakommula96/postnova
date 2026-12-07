// SPDX-License-Identifier: GPL-3.0-only

//! A small JMAP client (RFC 8620 core, RFC 8621 mail): only the methods the
//! app uses, over the `reqwest` client it already has.
//!
//! The cache is keyed by folder path and UID, as for IMAP. A JMAP account's
//! folders are mailboxes named by their path of names ("Work/Clients"); its
//! messages get UIDs made up here, newest highest, with the server's email
//! id kept next to them (`remote_id`). The first sync numbers the newest
//! messages down from [`FIRST_UID`]; new mail counts up from the highest,
//! older mail down from the lowest.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::config::{AccountConfig, Security, ServerConfig};
use crate::db::{Db, FolderState, NewMessage};
use crate::error::{Error, Result};
use crate::imap::{Credential, INITIAL_WINDOW};
use crate::models::{AccountId, Folder, FolderId, FolderRole};

/// UID of the newest message at the first sync.
const FIRST_UID: u32 = 1 << 31;
/// How long one request may take, downloads included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Larger messages are not downloaded ahead of being opened.
const PREFETCH_MAX_BYTES: u64 = 512 * 1024;
/// Ids asked for at once with `Email/query`.
const QUERY_PAGE: usize = 500;

const CORE: &str = "urn:ietf:params:jmap:core";
const MAIL: &str = "urn:ietf:params:jmap:mail";
const SUBMISSION: &str = "urn:ietf:params:jmap:submission";

/// The header fields the cache keeps, as for IMAP.
const HEADERS: &[&str] = &[
    "From",
    "To",
    "Cc",
    "Subject",
    "Date",
    "Message-ID",
    "In-Reply-To",
    "References",
    "Content-Type",
];

/// A mailbox as the app names it.
#[derive(Debug, Clone)]
struct Mailbox {
    id: String,
    /// Names from the top down, joined with `/`.
    path: String,
    name: String,
    role: Option<FolderRole>,
}

/// A logged-in JMAP session.
pub struct Jmap {
    http: reqwest::Client,
    authorization: String,
    account: String,
    api_url: String,
    download_url: String,
    upload_url: String,
    event_source_url: String,
    max_get: usize,
    mailboxes: Vec<Mailbox>,
    /// The cache, for turning UIDs into the server's ids.
    cache: Option<(Arc<Mutex<Db>>, AccountId)>,
}

/// The web origin of a server (`https://host[:port]`).
pub fn origin(server: &ServerConfig) -> String {
    session_url(server)
        .trim_end_matches("/.well-known/jmap")
        .to_owned()
}

/// Where the JMAP session resource of an account lives: the account's
/// incoming server, at `/.well-known/jmap`.
pub fn session_url(server: &ServerConfig) -> String {
    let (scheme, default_port) = match server.security {
        Security::None => ("http", 80),
        _ => ("https", 443),
    };
    let host = if server.host.contains(':') && !server.host.starts_with('[') {
        format!("[{}]", server.host)
    } else {
        server.host.clone()
    };
    if server.port == default_port {
        format!("{scheme}://{host}/.well-known/jmap")
    } else {
        format!("{scheme}://{host}:{}/.well-known/jmap", server.port)
    }
}

fn http_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        Error::Timeout
    } else if e.is_connect() {
        Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            e.to_string(),
        ))
    } else {
        Error::Jmap(e.to_string())
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Jmap(format!("the server's answer lacks {key}")))
}

fn role(name: &str) -> Option<FolderRole> {
    Some(match name {
        "inbox" => FolderRole::Inbox,
        "drafts" => FolderRole::Drafts,
        "sent" => FolderRole::Sent,
        "archive" => FolderRole::Archive,
        "junk" => FolderRole::Junk,
        "trash" => FolderRole::Trash,
        _ => return None,
    })
}

/// Fills a URL template from the session (`{accountId}` and the like).
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut url = template.to_owned();
    for (key, value) in values {
        let encoded: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
        url = url.replace(&format!("{{{key}}}"), &encoded);
    }
    url
}

impl Jmap {
    /// Fetches the session resource, which also checks the login.
    pub async fn connect(config: &AccountConfig, credential: &Credential) -> Result<Self> {
        let http = crate::http::server_client(Some(REQUEST_TIMEOUT))
            .ok_or_else(|| Error::Tls("no TLS configuration".into()))?;
        let authorization = match credential {
            Credential::Password(password) => format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD
                    .encode(format!("{}:{password}", config.username))
            ),
            Credential::Token(token) => format!("Bearer {token}"),
        };
        let url = session_url(&config.imap);
        let response = http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, &authorization)
            .send()
            .await
            .map_err(http_error)?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(Error::Auth("wrong user name or password".into()));
        }
        if !status.is_success() {
            return Err(Error::Jmap(format!("{url} answered {status}")));
        }
        let body = response.bytes().await.map_err(http_error)?;
        let session: Value = serde_json::from_slice(&body)
            .map_err(|e| Error::Jmap(format!("not a JMAP session: {e}")))?;
        let account = session
            .pointer(&format!("/primaryAccounts/{}", MAIL.replace('/', "~1")))
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Jmap("the account has no mail".into()))?
            .to_owned();
        let max_get = session
            .pointer(&format!(
                "/capabilities/{}/maxObjectsInGet",
                CORE.replace('/', "~1")
            ))
            .and_then(Value::as_u64)
            .map_or(QUERY_PAGE, |n| (n as usize).clamp(1, QUERY_PAGE));
        tracing::debug!(url, account, "JMAP session");
        Ok(Self {
            http,
            authorization,
            account,
            api_url: str_of(&session, "apiUrl")?.to_owned(),
            download_url: str_of(&session, "downloadUrl")?.to_owned(),
            upload_url: str_of(&session, "uploadUrl")?.to_owned(),
            event_source_url: session
                .get("eventSourceUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            max_get,
            mailboxes: Vec::new(),
            cache: None,
        })
    }

    /// Lets the session turn the cache's UIDs into the server's ids.
    pub fn attach(&mut self, db: Arc<Mutex<Db>>, account: AccountId) {
        self.cache = Some((db, account));
    }

    /// Calls methods in one request; returns each one's arguments, in order.
    async fn call(&self, calls: Vec<(&str, Value)>) -> Result<Vec<Value>> {
        self.call_using(&[CORE, MAIL], calls).await
    }

    /// [`Self::call`] with other capabilities.
    async fn call_using(&self, using: &[&str], calls: Vec<(&str, Value)>) -> Result<Vec<Value>> {
        let method_calls: Vec<Value> = calls
            .into_iter()
            .enumerate()
            .map(|(i, (name, args))| json!([name, args, i.to_string()]))
            .collect();
        let request = json!({ "using": using, "methodCalls": method_calls });
        let response = self
            .http
            .post(&self.api_url)
            .header(reqwest::header::AUTHORIZATION, &self.authorization)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(request.to_string())
            .send()
            .await
            .map_err(http_error)?;
        let status = response.status();
        let body = response.bytes().await.map_err(http_error)?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Error::Auth("the server no longer accepts the login".into()));
        }
        if !status.is_success() {
            let text = String::from_utf8_lossy(&body);
            return Err(Error::Jmap(format!("{status}: {}", text.trim())));
        }
        let mut answer: Value = serde_json::from_slice(&body)
            .map_err(|e| Error::Jmap(format!("unreadable answer: {e}")))?;
        let Some(Value::Array(responses)) = answer.get_mut("methodResponses").map(Value::take)
        else {
            return Err(Error::Jmap("the answer has no method responses".into()));
        };
        responses
            .into_iter()
            .map(|r| match r {
                Value::Array(mut parts) if parts.len() == 3 => {
                    let args = parts[1].take();
                    if parts[0] == "error" {
                        let kind = args.get("type").and_then(Value::as_str).unwrap_or("error");
                        let detail = args
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        Err(Error::Jmap(format!("{kind} {detail}").trim().to_owned()))
                    } else {
                        Ok(args)
                    }
                }
                _ => Err(Error::Jmap("malformed method response".into())),
            })
            .collect()
    }

    async fn call_one(&self, name: &str, mut args: Value) -> Result<Value> {
        args["accountId"] = json!(self.account);
        self.call(vec![(name, args)])
            .await?
            .pop()
            .ok_or_else(|| Error::Jmap("no answer".into()))
    }

    /// Fails with what an `Email/set` or `Mailbox/set` did not do.
    fn check_set(answer: &Value) -> Result<()> {
        for key in ["notCreated", "notUpdated", "notDestroyed"] {
            if let Some(failed) = answer.get(key).and_then(Value::as_object)
                && let Some((id, why)) = failed.iter().next()
            {
                let kind = why.get("type").and_then(Value::as_str).unwrap_or("error");
                let detail = why
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return Err(Error::Jmap(
                    format!("{id}: {kind} {detail}").trim().to_owned(),
                ));
            }
        }
        Ok(())
    }

    // ---- mailboxes -------------------------------------------------------

    async fn load_mailboxes(&mut self) -> Result<()> {
        let answer = self
            .call_one(
                "Mailbox/get",
                json!({ "ids": null, "properties": ["id", "name", "parentId", "role"] }),
            )
            .await?;
        let list = answer
            .get("list")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let by_id: HashMap<&str, &Value> = list
            .iter()
            .filter_map(|m| Some((m.get("id")?.as_str()?, m)))
            .collect();
        fn path_of<'a>(by_id: &HashMap<&str, &'a Value>, mut m: &'a Value) -> String {
            let mut names = Vec::new();
            // Bounded, in case of a loop of parents.
            for _ in 0..32 {
                names.push(m.get("name").and_then(Value::as_str).unwrap_or_default());
                match m.get("parentId").and_then(Value::as_str) {
                    Some(parent) if by_id.contains_key(parent) => m = by_id[parent],
                    _ => break,
                }
            }
            names.reverse();
            names.join("/")
        }
        self.mailboxes = list
            .iter()
            .filter_map(|m| {
                Some(Mailbox {
                    id: m.get("id")?.as_str()?.to_owned(),
                    path: path_of(&by_id, m),
                    name: m.get("name")?.as_str()?.to_owned(),
                    role: m.get("role").and_then(Value::as_str).and_then(role),
                })
            })
            .collect();
        // A top-level "Archive" or "Junk" without the role (made by another
        // app, or over IMAP) is that folder when no other has the role.
        for (wanted, names) in [
            (FolderRole::Archive, &["archive"][..]),
            (FolderRole::Junk, &["junk", "spam"][..]),
        ] {
            if self.mailboxes.iter().any(|m| m.role == Some(wanted)) {
                continue;
            }
            if let Some(m) = self.mailboxes.iter_mut().find(|m| {
                m.role.is_none()
                    && !m.path.contains('/')
                    && names.contains(&m.name.to_ascii_lowercase().as_str())
            }) {
                m.role = Some(wanted);
            }
        }
        Ok(())
    }

    /// The id of the mailbox at `path`.
    async fn mailbox_id(&mut self, path: &str) -> Result<String> {
        if let Some(m) = self.mailboxes.iter().find(|m| m.path == path) {
            return Ok(m.id.clone());
        }
        self.load_mailboxes().await?;
        self.mailboxes
            .iter()
            .find(|m| m.path == path)
            .map(|m| m.id.clone())
            .ok_or(Error::NotFound("folder"))
    }

    /// The account's folders: path, display name and role.
    pub async fn list_folders(&mut self) -> Result<Vec<(String, String, Option<FolderRole>)>> {
        self.load_mailboxes().await?;
        Ok(self
            .mailboxes
            .iter()
            .map(|m| (m.path.clone(), m.name.clone(), m.role))
            .collect())
    }

    pub async fn create_folder(&mut self, path: &str) -> Result<()> {
        let (parent, name) = match path.rsplit_once('/') {
            Some((parent, name)) => (Some(self.mailbox_id(parent).await?), name),
            None => (None, path),
        };
        // The app makes Archive and Junk when an account has neither: they
        // get the role too, so they are found by it.
        if self.mailboxes.is_empty() {
            self.load_mailboxes().await?;
        }
        let special = match name.to_ascii_lowercase().as_str() {
            "archive" if parent.is_none() => Some("archive"),
            "junk" if parent.is_none() => Some("junk"),
            _ => None,
        }
        .filter(|r| !self.mailboxes.iter().any(|m| m.role == role(r)));
        let answer = self
            .call_one(
                "Mailbox/set",
                json!({ "create": { "new": { "name": name, "parentId": parent, "role": special } } }),
            )
            .await?;
        Self::check_set(&answer)?;
        self.mailboxes.clear();
        Ok(())
    }

    /// Deletes a folder and the messages in it, as IMAP does.
    pub async fn delete_folder(&mut self, path: &str) -> Result<()> {
        let id = self.mailbox_id(path).await?;
        let answer = self
            .call_one(
                "Mailbox/set",
                json!({ "destroy": [id], "onDestroyRemoveEmails": true }),
            )
            .await?;
        Self::check_set(&answer)?;
        self.mailboxes.clear();
        Ok(())
    }

    // ---- uids ------------------------------------------------------------

    fn cache(&self) -> Result<&(Arc<Mutex<Db>>, AccountId)> {
        self.cache
            .as_ref()
            .ok_or_else(|| Error::Jmap("no cache attached to the session".into()))
    }

    fn folder_id(&self, path: &str) -> Result<FolderId> {
        let (db, account) = self.cache()?;
        db.lock()
            .unwrap()
            .folders(*account)?
            .into_iter()
            .find(|f| f.path == path)
            .map(|f| f.id)
            .ok_or(Error::NotFound("folder"))
    }

    /// The server's ids of cached messages, in the order of `uids`;
    /// messages the cache does not know are left out.
    fn remote_ids(&self, path: &str, uids: &[u32]) -> Result<Vec<(u32, String)>> {
        let folder = self.folder_id(path)?;
        let (db, _) = self.cache()?;
        let known: HashMap<u32, String> =
            db.lock().unwrap().remote_ids(folder)?.into_iter().collect();
        Ok(uids
            .iter()
            .filter_map(|u| Some((*u, known.get(u)?.clone())))
            .collect())
    }

    // ---- sync ------------------------------------------------------------

    /// The message count of a folder.
    pub async fn folder_state(&mut self, folder: &Folder) -> Result<FolderState> {
        let id = self.mailbox_id(&folder.path).await?;
        let answer = self
            .call_one(
                "Mailbox/get",
                json!({ "ids": [id], "properties": ["totalEmails"] }),
            )
            .await?;
        let total = answer
            .pointer("/list/0/totalEmails")
            .and_then(Value::as_u64)
            .ok_or(Error::NotFound("folder"))?;
        Ok(FolderState {
            uid_next: None,
            modseq: None,
            messages: Some(total as u32),
        })
    }

    /// Ids in a mailbox, newest first, from `position`; and how many it has.
    async fn query(
        &self,
        mailbox: &str,
        position: usize,
        limit: usize,
    ) -> Result<(Vec<String>, usize)> {
        self.query_filter(json!({ "inMailbox": mailbox }), position, limit)
            .await
    }

    async fn query_filter(
        &self,
        filter: Value,
        position: usize,
        limit: usize,
    ) -> Result<(Vec<String>, usize)> {
        let answer = self
            .call_one(
                "Email/query",
                json!({
                    "filter": filter,
                    "sort": [{ "property": "receivedAt", "isAscending": false }],
                    "position": position,
                    "limit": limit,
                    "calculateTotal": true,
                }),
            )
            .await?;
        let ids = answer
            .get("ids")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(|i| i.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let total = answer.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
        Ok((ids, total))
    }

    /// `Email/get` in batches the server accepts.
    async fn get_emails(&self, ids: &[String], properties: Value) -> Result<Vec<Value>> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(self.max_get) {
            let answer = self
                .call_one(
                    "Email/get",
                    json!({ "ids": chunk, "properties": properties }),
                )
                .await?;
            if let Some(Value::Array(list)) = answer.get("list") {
                out.extend(list.iter().cloned());
            }
        }
        Ok(out)
    }

    /// Headers of messages, ready for the cache, each with the UID that
    /// `uid_for` gives its id.
    async fn headers(
        &self,
        ids: &[String],
        mut uid_for: impl FnMut(&str) -> u32,
    ) -> Result<Vec<NewMessage>> {
        let mut properties = vec![
            "id".to_owned(),
            "keywords".into(),
            "receivedAt".into(),
            "hasAttachment".into(),
        ];
        properties.extend(HEADERS.iter().map(|h| format!("header:{h}:asRaw")));
        let emails = self.get_emails(ids, json!(properties)).await?;
        let by_id: HashMap<&str, &Value> = emails
            .iter()
            .filter_map(|e| Some((e.get("id")?.as_str()?, e)))
            .collect();
        // In the order asked, so UIDs follow it.
        Ok(ids
            .iter()
            .filter_map(|id| Some(to_message(by_id.get(id.as_str())?, uid_for(id))))
            .collect())
    }

    /// Brings the cache's copy of the folder up to date. Returns how many
    /// messages are new.
    pub async fn sync_folder(
        &mut self,
        db: &Mutex<Db>,
        folder: &Folder,
        recent_flags: bool,
    ) -> Result<usize> {
        let started = std::time::Instant::now();
        let mailbox = self.mailbox_id(&folder.path).await?;
        db.lock().unwrap().set_uid_validity(folder.id, 1)?;
        let cached: HashMap<String, u32> = db
            .lock()
            .unwrap()
            .remote_ids(folder.id)?
            .into_iter()
            .map(|(uid, id)| (id, uid))
            .collect();

        if cached.is_empty() {
            let (ids, _) = self.query(&mailbox, 0, INITIAL_WINDOW as usize).await?;
            let mut next = FIRST_UID;
            let new = self
                .headers(&ids, |_| {
                    next -= 1;
                    next + 1
                })
                .await?;
            let mut cache = db.lock().unwrap();
            cache.retain_uids(folder.id, &HashSet::new())?;
            cache.insert_messages(folder.id, &new)?;
            tracing::info!(
                folder = folder.path,
                new = new.len(),
                first_sync = true,
                "folder synced"
            );
            return Ok(new.len());
        }

        // The server's ids, newest first, until every cached one was seen:
        // cached ones not seen are gone.
        let mut server: Vec<String> = Vec::new();
        let mut seen = 0;
        loop {
            let (page, total) = self.query(&mailbox, server.len(), QUERY_PAGE).await?;
            seen += page.iter().filter(|id| cached.contains_key(*id)).count();
            let done =
                page.is_empty() || seen == cached.len() || server.len() + page.len() >= total;
            server.extend(page);
            if done {
                break;
            }
        }
        let alive: HashSet<u32> = server
            .iter()
            .filter_map(|id| cached.get(id))
            .copied()
            .collect();
        // Newer than anything cached: new mail. Missing between cached ones
        // (moved back here, or a failed insert): fetched again. Only within
        // a window as large as the cache plus the new mail, as the listing
        // may have gone much further back to find every cached message.
        let first_known = server.iter().position(|id| cached.contains_key(id));
        let window = match first_known {
            Some(new) => new + cached.len(),
            None => INITIAL_WINDOW as usize,
        };
        // When no cached message is left there is no telling new from old:
        // nothing is announced as new.
        let new = first_known.unwrap_or(0);
        let missing: Vec<String> = server
            .iter()
            .take(window)
            .filter(|id| !cached.contains_key(*id))
            .rev()
            .cloned()
            .collect();
        let max = db.lock().unwrap().max_uid(folder.id)?.unwrap_or(FIRST_UID);
        let mut next = max;
        let fetched = self
            .headers(&missing, |_| {
                next += 1;
                next
            })
            .await?;

        // Flags of the newest cached messages (all of them unless
        // `recent_flags`).
        let mut known: Vec<&String> = server
            .iter()
            .filter(|id| cached.contains_key(*id))
            .collect();
        if recent_flags {
            known.truncate(INITIAL_WINDOW as usize);
        }
        let known: Vec<String> = known.into_iter().cloned().collect();
        let emails = self.get_emails(&known, json!(["id", "keywords"])).await?;
        let flags: Vec<(u32, crate::db::Flags)> = emails
            .iter()
            .filter_map(|e| {
                let uid = *cached.get(e.get("id")?.as_str()?)?;
                Some((uid, flags(e)))
            })
            .collect();

        let mut cache = db.lock().unwrap();
        let removed = cache.retain_uids(folder.id, &alive)?;
        cache.update_flags(folder.id, &flags)?;
        cache.insert_messages(folder.id, &fetched)?;
        drop(cache);
        tracing::info!(
            folder = folder.path,
            new,
            refetched = fetched.len() - new.min(fetched.len()),
            removed,
            ms = started.elapsed().as_millis() as u64,
            "folder synced"
        );
        Ok(new.min(fetched.len()))
    }

    /// Downloads up to `batch` more of the folder's older headers. Returns
    /// how many came, and how many of how many the cache now holds.
    pub async fn download_older(
        &mut self,
        db: &Mutex<Db>,
        folder: &Folder,
        batch: u32,
    ) -> Result<(usize, u32, u32)> {
        let mailbox = self.mailbox_id(&folder.path).await?;
        let known: HashSet<String> = db
            .lock()
            .unwrap()
            .remote_ids(folder.id)?
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        let have = known.len();
        let (ids, total) = self.query(&mailbox, have, batch as usize).await?;
        let ids: Vec<String> = ids.into_iter().filter(|id| !known.contains(id)).collect();
        if ids.is_empty() {
            return Ok((0, total as u32, total as u32));
        }
        let mut next = db.lock().unwrap().min_uid(folder.id)?.unwrap_or(FIRST_UID);
        let older = self
            .headers(&ids, |_| {
                next -= 1;
                next
            })
            .await?;
        db.lock().unwrap().insert_messages(folder.id, &older)?;
        let have = db.lock().unwrap().uids(folder.id)?.len() as u32;
        Ok((older.len(), have.min(total as u32), total as u32))
    }

    /// Finds messages matching a search in one folder, and caches up to
    /// `limit` of those not downloaded yet. Returns how many were added.
    pub async fn search(
        &mut self,
        db: &Mutex<Db>,
        folder: &Folder,
        query: &str,
        limit: usize,
    ) -> Result<usize> {
        let Some(filter) = crate::search::Query::parse(query).jmap_filter() else {
            return Ok(0);
        };
        let mailbox = self.mailbox_id(&folder.path).await?;
        let filter = json!({
            "operator": "AND",
            "conditions": [{ "inMailbox": mailbox }, filter],
        });
        let known: HashSet<String> = db
            .lock()
            .unwrap()
            .remote_ids(folder.id)?
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        let (ids, _) = self.query_filter(filter, 0, QUERY_PAGE).await?;
        let mut ids: Vec<String> = ids.into_iter().filter(|id| !known.contains(id)).collect();
        ids.truncate(limit);
        if ids.is_empty() {
            return Ok(0);
        }
        let mut next = db.lock().unwrap().min_uid(folder.id)?.unwrap_or(FIRST_UID);
        let found = self
            .headers(&ids, |_| {
                next -= 1;
                next
            })
            .await?;
        db.lock().unwrap().insert_messages(folder.id, &found)?;
        tracing::info!(
            folder = folder.path,
            added = found.len(),
            "server search results cached"
        );
        Ok(found.len())
    }

    // ---- bodies ----------------------------------------------------------

    async fn download(&self, blob: &str) -> Result<Vec<u8>> {
        let url = fill(
            &self.download_url,
            &[
                ("accountId", &self.account),
                ("blobId", blob),
                ("name", "message.eml"),
                ("type", "message/rfc822"),
            ],
        );
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, &self.authorization)
            .send()
            .await
            .map_err(http_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Jmap(format!("download answered {status}")));
        }
        Ok(response.bytes().await.map_err(http_error)?.to_vec())
    }

    /// One whole message (RFC 5322 bytes).
    pub async fn fetch_raw(&mut self, folder: &str, uid: u32) -> Result<Vec<u8>> {
        let (_, id) = self
            .remote_ids(folder, &[uid])?
            .pop()
            .ok_or(Error::NotFound("message on server"))?;
        let email = self
            .get_emails(std::slice::from_ref(&id), json!(["blobId"]))
            .await?;
        let blob = email
            .first()
            .and_then(|e| e.get("blobId")?.as_str())
            .ok_or(Error::NotFound("message on server"))?;
        self.download(blob).await
    }

    /// Several whole messages; very large ones are left out.
    pub async fn fetch_raw_many(
        &mut self,
        folder: &str,
        uids: &[u32],
    ) -> Result<Vec<(u32, Vec<u8>)>> {
        let ids = self.remote_ids(folder, uids)?;
        let uid_of: HashMap<&str, u32> = ids.iter().map(|(u, id)| (id.as_str(), *u)).collect();
        let only_ids: Vec<String> = ids.iter().map(|(_, id)| id.clone()).collect();
        let emails = self
            .get_emails(&only_ids, json!(["id", "blobId", "size"]))
            .await?;
        let small: Vec<(u32, String)> = emails
            .iter()
            .filter(|e| {
                e.get("size")
                    .and_then(Value::as_u64)
                    .is_some_and(|s| s <= PREFETCH_MAX_BYTES)
            })
            .filter_map(|e| {
                let uid = *uid_of.get(e.get("id")?.as_str()?)?;
                Some((uid, e.get("blobId")?.as_str()?.to_owned()))
            })
            .collect();
        let this = &*self;
        let mut out = Vec::with_capacity(small.len());
        for batch in small.chunks(4) {
            let downloads = batch
                .iter()
                .map(|(uid, blob)| async move { this.download(blob).await.map(|raw| (*uid, raw)) });
            for result in futures::future::join_all(downloads).await {
                out.push(result?);
            }
        }
        Ok(out)
    }

    // ---- changes ---------------------------------------------------------

    /// Applies the same patch to messages of a folder.
    async fn update(&self, folder: &str, uids: &[u32], patch: Value) -> Result<()> {
        let ids = self.remote_ids(folder, uids)?;
        for chunk in ids.chunks(self.max_get) {
            let update: serde_json::Map<String, Value> = chunk
                .iter()
                .map(|(_, id)| (id.clone(), patch.clone()))
                .collect();
            let answer = self
                .call_one("Email/set", json!({ "update": update }))
                .await?;
            Self::check_set(&answer)?;
        }
        Ok(())
    }

    /// Sets (`on`) or clears a keyword (`$seen`, `$flagged`…).
    pub async fn set_keyword(
        &mut self,
        folder: &str,
        uids: &[u32],
        keyword: &str,
        on: bool,
    ) -> Result<()> {
        let value = if on { json!(true) } else { Value::Null };
        self.update(
            folder,
            uids,
            json!({ format!("keywords/{keyword}"): value }),
        )
        .await
    }

    /// Moves messages from one folder to another.
    pub async fn move_messages(&mut self, from: &str, uids: &[u32], to: &str) -> Result<()> {
        let from_id = self.mailbox_id(from).await?;
        let to_id = self.mailbox_id(to).await?;
        self.update(
            from,
            uids,
            json!({
                format!("mailboxIds/{from_id}"): null,
                format!("mailboxIds/{to_id}"): true,
            }),
        )
        .await
    }

    async fn destroy(&self, ids: &[String]) -> Result<()> {
        for chunk in ids.chunks(self.max_get) {
            let answer = self
                .call_one("Email/set", json!({ "destroy": chunk }))
                .await?;
            Self::check_set(&answer)?;
        }
        Ok(())
    }

    /// Deletes messages for good.
    pub async fn delete_messages(&mut self, folder: &str, uids: &[u32]) -> Result<()> {
        let ids: Vec<String> = self
            .remote_ids(folder, uids)?
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        self.destroy(&ids).await
    }

    /// Uploads a message; returns its blob id.
    async fn upload(&self, raw: &[u8]) -> Result<String> {
        let url = fill(&self.upload_url, &[("accountId", &self.account)]);
        let response = self
            .http
            .post(&url)
            .header(reqwest::header::AUTHORIZATION, &self.authorization)
            .header(reqwest::header::CONTENT_TYPE, "message/rfc822")
            .body(raw.to_vec())
            .send()
            .await
            .map_err(http_error)?;
        let status = response.status();
        let body = response.bytes().await.map_err(http_error)?;
        if !status.is_success() {
            return Err(Error::Jmap(format!("upload answered {status}")));
        }
        let uploaded: Value = serde_json::from_slice(&body)
            .map_err(|e| Error::Jmap(format!("unreadable upload answer: {e}")))?;
        Ok(str_of(&uploaded, "blobId")?.to_owned())
    }

    /// Uploads a message and files it in a folder with these keywords.
    pub async fn import(&mut self, folder: &str, raw: &[u8], keywords: &[&str]) -> Result<()> {
        let mailbox = self.mailbox_id(folder).await?;
        let blob = self.upload(raw).await?;
        let keywords: serde_json::Map<String, Value> = keywords
            .iter()
            .map(|k| ((*k).to_owned(), json!(true)))
            .collect();
        let answer = self
            .call_one(
                "Email/import",
                json!({ "emails": { "new": {
                    "blobId": blob,
                    "mailboxIds": { mailbox: true },
                    "keywords": keywords,
                } } }),
            )
            .await?;
        Self::check_set(&answer)
    }

    /// Deletes the messages of a folder with this Message-ID (without angle
    /// brackets). Returns how many.
    pub async fn delete_by_message_id(&mut self, folder: &str, message_id: &str) -> Result<usize> {
        let mailbox = self.mailbox_id(folder).await?;
        let wanted = format!("<{message_id}>");
        let (mut ids, _) = self
            .query_filter(
                json!({ "operator": "AND", "conditions": [
                    { "inMailbox": mailbox },
                    { "header": ["Message-ID", wanted] },
                ] }),
                0,
                QUERY_PAGE,
            )
            .await?;
        if ids.is_empty() {
            // As over IMAP, a server may not search this header: compare
            // the folder's Message-IDs here (drafts folders are small).
            let mut all = Vec::new();
            loop {
                let (page, total) = self.query(&mailbox, all.len(), QUERY_PAGE).await?;
                let done = page.is_empty() || all.len() + page.len() >= total;
                all.extend(page);
                if done {
                    break;
                }
            }
            ids = self
                .get_emails(&all, json!(["id", "messageId"]))
                .await?
                .iter()
                .filter(|e| {
                    e.get("messageId")
                        .and_then(Value::as_array)
                        .is_some_and(|m| m.iter().any(|v| v.as_str() == Some(message_id)))
                })
                .filter_map(|e| Some(e.get("id")?.as_str()?.to_owned()))
                .collect();
        }
        self.destroy(&ids).await?;
        Ok(ids.len())
    }

    // ---- sending ---------------------------------------------------------

    /// Sends a message: files it in `sent` (the Sent folder's path), then
    /// submits it for delivery to the envelope's recipients. Without a Sent
    /// folder the copy is filed in the inbox and deleted once submitted.
    pub async fn send(
        &mut self,
        raw: &[u8],
        from: &str,
        to: &[String],
        sent: Option<&str>,
    ) -> Result<()> {
        let identities = self
            .call_using(
                &[CORE, MAIL, SUBMISSION],
                vec![(
                    "Identity/get",
                    json!({ "accountId": self.account, "ids": null }),
                )],
            )
            .await?
            .pop()
            .and_then(|a| a.get("list").cloned())
            .and_then(|l| l.as_array().cloned())
            .unwrap_or_default();
        let identity = pick_identity(&identities, from)
            .ok_or_else(|| Error::Jmap(format!("the server has no identity to send as {from}")))?;
        let (mailbox, keep) = match sent {
            Some(path) => (self.mailbox_id(path).await?, true),
            None => {
                if self.mailboxes.is_empty() {
                    self.load_mailboxes().await?;
                }
                let inbox = self
                    .mailboxes
                    .iter()
                    .find(|m| m.role == Some(FolderRole::Inbox))
                    .ok_or(Error::NotFound("folder to send from"))?;
                (inbox.id.clone(), false)
            }
        };
        let blob = self.upload(raw).await?;
        let rcpt: Vec<Value> = to.iter().map(|a| json!({ "email": a })).collect();
        let mut submission = json!({
            "accountId": self.account,
            "create": { "send": {
                "identityId": identity,
                "emailId": "#new",
                "envelope": { "mailFrom": { "email": from }, "rcptTo": rcpt },
            } },
        });
        if !keep {
            submission["onSuccessDestroyEmail"] = json!(["#send"]);
        }
        let answers = self
            .call_using(
                &[CORE, MAIL, SUBMISSION],
                vec![
                    (
                        "Email/import",
                        json!({
                            "accountId": self.account,
                            "emails": { "new": {
                                "blobId": blob,
                                "mailboxIds": { mailbox: true },
                                "keywords": { "$seen": true },
                            } },
                        }),
                    ),
                    ("EmailSubmission/set", submission),
                ],
            )
            .await?;
        let imported = answers
            .first()
            .ok_or_else(|| Error::Jmap("no answer".into()))?;
        Self::check_set(imported)?;
        let email = imported
            .pointer("/created/new/id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let submitted = answers
            .get(1)
            .ok_or_else(|| Error::Jmap("no answer".into()))
            .and_then(Self::check_set);
        if let Err(e) = submitted {
            // Not sent: the copy must not stay in Sent.
            if let Some(email) = email {
                let _ = self.destroy(&[email]).await;
            }
            return Err(e);
        }
        Ok(())
    }

    // ---- push ------------------------------------------------------------

    /// Whether the server offers an event stream of changes.
    pub fn supports_push(&self) -> bool {
        !self.event_source_url.is_empty()
    }

    /// The account's current `Email` state.
    async fn email_state(&self) -> Result<String> {
        let answer = self
            .call_one("Email/get", json!({ "ids": [], "properties": ["id"] }))
            .await?;
        Ok(str_of(&answer, "state")?.to_owned())
    }

    /// Waits until mail in the account changes or `refresh` passes.
    /// `Ok(true)` when something changed.
    pub async fn wait_for_change(
        &self,
        refresh: Duration,
        command_timeout: Duration,
    ) -> Result<bool> {
        let before = tokio::time::timeout(command_timeout, self.email_state())
            .await
            .map_err(|_| Error::Timeout)??;
        let url = fill(
            &self.event_source_url,
            &[("types", "Email"), ("closeafter", "no"), ("ping", "60")],
        );
        let stream = crate::http::server_client(None)
            .ok_or_else(|| Error::Tls("no TLS configuration".into()))?;
        let wait = async {
            let mut response = stream
                .get(&url)
                .header(reqwest::header::AUTHORIZATION, &self.authorization)
                .header(reqwest::header::ACCEPT, "text/event-stream")
                .send()
                .await
                .map_err(http_error)?;
            if !response.status().is_success() {
                return Err(Error::Jmap(format!(
                    "event stream answered {}",
                    response.status()
                )));
            }
            let mut buffer = String::new();
            while let Some(chunk) = response.chunk().await.map_err(http_error)? {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                // Events end with a blank line.
                while let Some(end) = buffer.find("\n\n") {
                    let event: String = buffer.drain(..end + 2).collect();
                    if let Some(state) = changed_email_state(&event, &self.account)
                        && state != before
                    {
                        return Ok(true);
                    }
                }
            }
            Err(Error::Io(std::io::ErrorKind::ConnectionAborted.into()))
        };
        match tokio::time::timeout(refresh, wait).await {
            Ok(result) => result,
            Err(_) => Ok(false),
        }
    }
}

/// The id of the identity to send as `from`: one with that address, or
/// one for the whole domain (`*@example.org`).
fn pick_identity(identities: &[Value], from: &str) -> Option<String> {
    let email = |i: &Value| {
        i.get("email")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let from = from.to_ascii_lowercase();
    let domain = from.rsplit_once('@').map(|(_, d)| format!("*@{d}"));
    identities
        .iter()
        .find(|i| email(i) == from)
        .or_else(|| identities.iter().find(|i| Some(email(i)) == domain))
        .and_then(|i| Some(i.get("id")?.as_str()?.to_owned()))
}

/// The new `Email` state an event-stream event announces for `account`.
fn changed_email_state(event: &str, account: &str) -> Option<String> {
    let mut kind = "message";
    let mut data = String::new();
    for line in event.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(v) = line.strip_prefix("event:") {
            kind = v.trim();
        } else if let Some(v) = line.strip_prefix("data:") {
            data.push_str(v.trim_start());
        }
    }
    if kind != "state" {
        return None;
    }
    let value: Value = serde_json::from_str(&data).ok()?;
    Some(
        value
            .pointer(&format!("/changed/{account}/Email"))?
            .as_str()?
            .to_owned(),
    )
}

fn keyword(email: &Value, name: &str) -> bool {
    email
        .get("keywords")
        .and_then(|k| k.get(name))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn flags(email: &Value) -> crate::db::Flags {
    crate::db::Flags {
        unread: !keyword(email, "$seen"),
        flagged: keyword(email, "$flagged"),
        answered: keyword(email, "$answered"),
        labels: None,
    }
}

/// An `Email/get` result as the cache keeps it.
fn to_message(email: &Value, uid: u32) -> NewMessage {
    let mut raw = String::new();
    for name in HEADERS {
        if let Some(value) = email
            .get(format!("header:{name}:asRaw"))
            .and_then(Value::as_str)
        {
            raw.push_str(name);
            raw.push(':');
            raw.push_str(value);
            raw.push_str("\r\n");
        }
    }
    raw.push_str("\r\n");
    let date = email
        .get("receivedAt")
        .and_then(Value::as_str)
        .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
        .map(|d| d.with_timezone(&Utc));
    let f = flags(email);
    let mut message = crate::parse::headers(uid, raw.as_bytes(), date, f.unread, f.flagged);
    message.answered = f.answered;
    message.has_attachments |= email
        .get("hasAttachment")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    message.remote_id = email.get("id").and_then(Value::as_str).map(str::to_owned);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_url_from_the_incoming_server() {
        let server = |host: &str, port, security| ServerConfig {
            host: host.into(),
            port,
            security,
        };
        assert_eq!(
            session_url(&server("mail.example.org", 443, Security::Tls)),
            "https://mail.example.org/.well-known/jmap"
        );
        assert_eq!(
            session_url(&server("127.0.0.1", 18080, Security::None)),
            "http://127.0.0.1:18080/.well-known/jmap"
        );
        assert_eq!(
            session_url(&server("::1", 8443, Security::StartTls)),
            "https://[::1]:8443/.well-known/jmap"
        );
    }

    #[test]
    fn email_state_from_an_event() {
        let event = "event: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"b\":{\"Email\":\"s2\",\"Mailbox\":\"m1\"}}}\n\n";
        assert_eq!(changed_email_state(event, "b").as_deref(), Some("s2"));
        assert_eq!(changed_email_state(event, "other"), None);
        assert_eq!(changed_email_state("event: ping\ndata: {}\n\n", "b"), None);
    }

    #[test]
    fn an_email_becomes_a_cached_message() {
        let email = json!({
            "id": "e1",
            "keywords": { "$seen": true, "$answered": true },
            "receivedAt": "2025-03-04T05:06:07Z",
            "hasAttachment": true,
            "header:From:asRaw": " Ada <ada@example.org>",
            "header:Subject:asRaw": " =?UTF-8?Q?Caf=C3=A9?=",
            "header:Message-ID:asRaw": " <m1@example.org>",
        });
        let m = to_message(&email, 7);
        assert_eq!(m.uid, 7);
        assert_eq!(m.remote_id.as_deref(), Some("e1"));
        assert_eq!(m.subject, "Café");
        assert_eq!(m.from.email, "ada@example.org");
        assert!(!m.unread && m.answered && !m.flagged && m.has_attachments);
        assert_eq!(m.message_id.as_deref(), Some("m1@example.org"));
    }

    #[test]
    fn identity_by_address_then_domain() {
        let ids = [
            json!({ "id": "1", "email": "ada@example.org" }),
            json!({ "id": "2", "email": "*@example.org" }),
        ];
        assert_eq!(pick_identity(&ids, "Ada@Example.org").as_deref(), Some("1"));
        assert_eq!(pick_identity(&ids, "bob@example.org").as_deref(), Some("2"));
        assert_eq!(pick_identity(&ids, "eve@elsewhere.net"), None);
    }

    #[test]
    fn templates_are_filled_and_encoded() {
        assert_eq!(
            fill(
                "https://h/d/{accountId}/{blobId}/{name}?accept={type}",
                &[
                    ("accountId", "a"),
                    ("blobId", "b"),
                    ("name", "message.eml"),
                    ("type", "message/rfc822"),
                ]
            ),
            "https://h/d/a/b/message.eml?accept=message%2Frfc822"
        );
    }
}
