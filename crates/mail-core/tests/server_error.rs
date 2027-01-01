// SPDX-License-Identifier: GPL-3.0-only

//! Gmail answers `NO System Error (Failure)` now and then, and goes on doing
//! so on a connection it has given up on. Such an answer is tried again on a
//! new connection; if that fails too, the change is kept to send later.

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

/// How often the server was asked for something, and on how many connections.
#[derive(Default)]
struct Seen {
    connections: AtomicUsize,
    stores: AtomicUsize,
}

/// An IMAP server whose first `broken` connections answer every STORE and
/// FETCH with a system error.
async fn server(broken: usize) -> (u16, Arc<Seen>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Seen::default());
    let count = seen.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let fails = count.connections.fetch_add(1, SeqCst) < broken;
            tokio::spawn(serve(socket, fails, count.clone()));
        }
    });
    (port, seen)
}

async fn serve(socket: tokio::net::TcpStream, fails: bool, seen: Arc<Seen>) -> std::io::Result<()> {
    let (read, mut write) = socket.into_split();
    let mut lines = BufReader::new(read).lines();
    write.write_all(b"* OK ready\r\n").await?;
    while let Some(line) = lines.next_line().await? {
        let (tag, command) = line.split_once(' ').unwrap_or((&line, ""));
        let command = command.to_ascii_uppercase();
        let store = command.starts_with("UID STORE");
        if store {
            seen.stores.fetch_add(1, SeqCst);
        }
        let reply = if fails && (store || command.starts_with("UID FETCH")) {
            format!("{tag} NO System Error (Failure)\r\n")
        } else if command.starts_with("SELECT") || command.starts_with("EXAMINE") {
            format!("* 1 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\n{tag} OK done\r\n")
        } else if command.starts_with("UID FETCH") {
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
async fn a_system_error_is_tried_again_on_a_new_connection() {
    let (port, seen) = server(1).await;
    let (service, id) = service(port);
    let body = service.body(id).await.expect("the message opens");
    assert_eq!(body.text.trim(), "Hello");
    assert_eq!(seen.connections.load(SeqCst), 2);
    // The broken connection was not kept: this goes over the good one.
    service.set_unread(id, false).await.unwrap();
    assert_eq!(seen.connections.load(SeqCst), 2);
    assert_eq!(seen.stores.load(SeqCst), 1);
    assert_eq!(service.pending_count().unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_the_server_cannot_make_is_kept_for_later() {
    let (port, seen) = server(usize::MAX).await;
    let (service, id) = service(port);
    service
        .set_unread(id, false)
        .await
        .expect("nothing to tell the user");
    assert_eq!(seen.stores.load(SeqCst), 2, "tried twice, no more");
    assert_eq!(service.pending_count().unwrap(), 1);
}
