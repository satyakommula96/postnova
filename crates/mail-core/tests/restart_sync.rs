// SPDX-License-Identifier: GPL-3.0-only

//! Retry (or the network coming back) must not wait behind a sync that is
//! stuck on a server that never answers: `restart_syncs` stops it at once.
//! And the inbox watcher getting through tells that the server is back,
//! though such a sync has not given up yet.

use std::sync::Arc;
use std::time::Duration;

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};
use mail_core::db::Db;
use mail_core::events::Event;
use mail_core::models::FolderRole;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_stops_a_stuck_sync() {
    // Takes connections and never says a word, like a dead link.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            open.push(socket);
        }
    });
    let config = config(port);
    let db = Db::in_memory().unwrap();
    let account = db.insert_account(&config).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(account.id, "secret").unwrap();
    let service = MailService::with_db(db, secrets);
    let mut events = service.subscribe();

    let sync = tokio::spawn({
        let service = service.clone();
        async move { service.sync_account(account.id).await }
    });
    // Let it reach the silent server.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!sync.is_finished(), "the sync should be waiting");
    service.restart_syncs();
    let stopped = tokio::time::timeout(Duration::from_secs(2), sync).await;
    assert!(stopped.is_ok(), "the sync kept waiting after a restart");
    // It says it stopped (so the app stops showing it as under way), and
    // nothing about how it went.
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(event);
    }
    assert_eq!(
        seen,
        vec![
            Event::SyncStarted(account.id),
            Event::SyncStopped(account.id),
        ]
    );
}

/// Answers like an IMAP server with an empty inbox.
async fn serve(socket: tokio::net::TcpStream) -> std::io::Result<()> {
    let (read, mut write) = socket.into_split();
    let mut lines = BufReader::new(read).lines();
    write.write_all(b"* OK ready\r\n").await?;
    while let Some(line) = lines.next_line().await? {
        let (tag, command) = line.split_once(' ').unwrap_or((&line, ""));
        let command = command.to_ascii_uppercase();
        let reply = if command.starts_with("CAPABILITY") {
            format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK done\r\n")
        } else if command.starts_with("SELECT") || command.starts_with("EXAMINE") {
            format!("* 0 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\n{tag} OK done\r\n")
        } else if command.starts_with("IDLE") {
            "+ idling\r\n".into()
        } else {
            format!("{tag} OK done\r\n")
        };
        write.write_all(reply.as_bytes()).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_watcher_tells_the_server_is_back() {
    // The first connection goes dead; the server answers the next ones.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _dead = listener.accept().await.unwrap();
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket));
        }
    });
    let mut db = Db::in_memory().unwrap();
    let account = db.insert_account(&config(port)).unwrap();
    let inbox = ("INBOX".into(), "INBOX".into(), Some(FolderRole::Inbox));
    db.replace_folders(account.id, &[inbox]).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(account.id, "secret").unwrap();
    let service = MailService::with_db(db, secrets);

    let sync = tokio::spawn({
        let service = service.clone();
        async move { service.sync_account(account.id).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut events = service.subscribe();
    service.watch(account.id);
    tokio::time::timeout(Duration::from_secs(5), async {
        while events.recv().await.unwrap() != Event::Reached(account.id) {}
    })
    .await
    .expect("the watcher connected and did not say so");
    assert!(!sync.is_finished(), "the sync should still be waiting");
    service.unwatch(account.id);
    sync.abort();
}
