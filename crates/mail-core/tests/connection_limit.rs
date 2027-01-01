// SPDX-License-Identifier: GPL-3.0-only

//! Servers limit how many connections an account may have open; Gmail
//! allows 15 for every mail app on every device together. Postnova keeps
//! to a few of its own, and a login refused for too many is not taken for
//! a wrong password.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};
use mail_core::db::{Db, NewMessage};
use mail_core::models::{Address, FolderRole, MessageId};
use mail_core::secrets::{MemoryStore, SecretStore};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn config(port: u16) -> AccountConfig {
    let server = ServerConfig {
        host: "127.0.0.1".into(),
        port,
        security: Security::None,
    };
    AccountConfig {
        carddav: None,
        caldav: None,
        aliases: Vec::new(),
        sieve: None,
        auth: Default::default(),
        signature: String::new(),
        label: String::new(),
        name: "Me".into(),
        email: "me@localhost".into(),
        username: "me".into(),
        imap: server.clone(),
        smtp: server,
    }
}

/// Logged-in connections open now, and the most open at once. Counted
/// from the login, not the TCP accept: Postnova closes a connection and
/// opens the next at once, and an accept counted before this server has
/// read the old one's close would count one too many.
#[derive(Default)]
struct Seen {
    open: AtomicUsize,
    most: AtomicUsize,
}

/// An IMAP server that takes a while over each message, or refuses every
/// login as Gmail does when it has too many connections.
async fn server(full: bool) -> (u16, Arc<Seen>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Seen::default());
    let count = seen.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let count = count.clone();
            tokio::spawn(async move {
                let logged_in = serve(socket, full, &count).await;
                if logged_in {
                    count.open.fetch_sub(1, SeqCst);
                }
            });
        }
    });
    (port, seen)
}

/// Serves one connection until it closes; whether it logged in.
async fn serve(socket: tokio::net::TcpStream, full: bool, seen: &Seen) -> bool {
    let mut logged_in = false;
    let _ = talk(socket, full, seen, &mut logged_in).await;
    logged_in
}

async fn talk(
    socket: tokio::net::TcpStream,
    full: bool,
    seen: &Seen,
    logged_in: &mut bool,
) -> std::io::Result<()> {
    let (read, mut write) = socket.into_split();
    let mut lines = BufReader::new(read).lines();
    write.write_all(b"* OK ready\r\n").await?;
    while let Some(line) = lines.next_line().await? {
        let (tag, command) = line.split_once(' ').unwrap_or((&line, ""));
        let command = command.to_ascii_uppercase();
        let reply = if full && command.starts_with("LOGIN") {
            format!("{tag} NO [ALERT] Too many simultaneous connections. (Failure)\r\n")
        } else if command.starts_with("LOGIN") {
            if !*logged_in {
                *logged_in = true;
                let open = seen.open.fetch_add(1, SeqCst) + 1;
                seen.most.fetch_max(open, SeqCst);
            }
            format!("{tag} OK done\r\n")
        } else if command.starts_with("SELECT") || command.starts_with("EXAMINE") {
            format!("* 1 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\n{tag} OK done\r\n")
        } else if command.starts_with("UID FETCH") {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let raw = "Subject: Hi\r\n\r\nHello";
            format!(
                "* 1 FETCH (UID 1 BODY[] {{{}}}\r\n{raw})\r\n{tag} OK done\r\n",
                raw.len()
            )
        } else {
            format!("{tag} OK done\r\n")
        };
        write.write_all(reply.as_bytes()).await?;
    }
    Ok(())
}

fn service(port: u16) -> (MailService, MessageId) {
    let mut db = Db::in_memory().unwrap();
    let account = db.insert_account(&config(port)).unwrap();
    let inbox = ("INBOX".into(), "INBOX".into(), Some(FolderRole::Inbox));
    db.replace_folders(account.id, &[inbox]).unwrap();
    let folder = db.folders(account.id).unwrap()[0].id;
    let message = NewMessage {
        uid: 1,
        message_id: None,
        thread_key: None,
        references: Vec::new(),
        subject: "Hi".into(),
        from: Address {
            name: None,
            email: "ada@example.org".into(),
        },
        to: Vec::new(),
        cc: Vec::new(),
        date: chrono::Utc::now(),
        unread: true,
        flagged: false,
        answered: false,
        has_attachments: false,
        labels: Vec::new(),
    };
    db.insert_messages(folder, &[message]).unwrap();
    let id = db.messages(folder, 1).unwrap()[0].id;
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(account.id, "secret").unwrap();
    (MailService::with_db(db, secrets), id)
}

#[tokio::test(flavor = "multi_thread")]
async fn many_messages_opened_at_once_share_a_few_connections() {
    let (port, seen) = server(false).await;
    let (service, id) = service(port);
    let opened = futures::future::join_all((0..15).map(|_| service.body(id))).await;
    assert!(opened.iter().all(Result::is_ok), "every one opens");
    let most = seen.most.load(SeqCst);
    assert!((2..=6).contains(&most), "{most} connections at once");
}

#[tokio::test(flavor = "multi_thread")]
async fn too_many_connections_is_not_a_wrong_password() {
    let (port, _) = server(true).await;
    let credential = mail_core::backend::Credential::Password("secret".into());
    let refused = mail_core::backend::Connection::connect(&config(port), &credential).await;
    let error = refused.err().expect("the login is refused");
    assert!(
        matches!(error, mail_core::Error::TooManyConnections),
        "{error:?}"
    );
    assert!(error.is_temporary());
}
