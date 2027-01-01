// SPDX-License-Identifier: GPL-3.0-only

//! End-to-end test against a real IMAP/SMTP server. Opt-in:
//!
//! ```sh
//! docker run -d --rm --name cm-greenmail -p 3025:3025 -p 3143:3143 -p 3465:3465 -p 3993:3993 \
//!   -e GREENMAIL_OPTS="-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=$(echo {me,add,idle,drafts,outbox,offline,search,invite,older,unicode,attach,others,online,replies,folders,blocking,queued,bridge}:secret@localhost | tr ' ' ,)" \
//!   greenmail/standalone:2.1.2
//! cargo test -p mail-core --test greenmail -- --ignored
//! ```
//!
//! The same tests run against Stalwart (`scripts/stalwart-test-server.sh`),
//! which needs to be told its domain and that it logs in with the full
//! address:
//!
//! ```sh
//! scripts/stalwart-test-server.sh
//! MAIL_TEST_DOMAIN=example.org MAIL_TEST_FULL_LOGIN=1 \
//!   cargo test -p mail-core --test greenmail -- --ignored
//! ```
//!
//! With `MAIL_TEST_CALDAV_URL` set (Stalwart:
//! `http://127.0.0.1:18080/.well-known/caldav`) answered invitations are
//! checked in the calendar too.
//!
//! With `MAIL_TEST_CARDDAV_URL` set (Stalwart:
//! `http://127.0.0.1:18080/.well-known/carddav`) address books are tested
//! too.
//!
//! With `MAIL_TEST_SIEVE_PORT` set (Stalwart: 34190) server-side filters are
//! tested too, over ManageSieve at that port without TLS.
//!
//! Other settings: `MAIL_TEST_HOST` (or `GREENMAIL_HOST`), `MAIL_TEST_IMAP_PORT`
//! (3143) and `MAIL_TEST_SMTP_PORT` (3025).

use std::sync::Arc;

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};
use mail_core::db::Db;
use mail_core::models::{
    AccountId, Address, FolderRole, MessageSummary, Outgoing, OutgoingAttachment,
};
use mail_core::secrets::MemoryStore;
use mail_core::service::Destination;

thread_local! {
    static MAILBOX: std::cell::Cell<&'static str> = const { std::cell::Cell::new("me") };
}

/// Gives the running test a mailbox of its own: GreenMail refuses commands
/// on a mailbox while another session deletes from it, so tests sharing one
/// would fail each other. Each name must be among the server's users (see
/// the command above and `.github/workflows/ci.yml`).
fn mailbox(user: &'static str) {
    MAILBOX.with(|m| m.set(user));
}

/// A test server setting from the environment, or GreenMail's.
fn setting(name: &str, greenmail: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| greenmail.into())
}

/// The test server's mail domain: `localhost` on GreenMail.
fn domain() -> String {
    setting("MAIL_TEST_DOMAIN", "localhost")
}

/// The running test's address.
fn me() -> String {
    format!("{}@{}", MAILBOX.with(std::cell::Cell::get), domain())
}

fn config() -> AccountConfig {
    let host = std::env::var("MAIL_TEST_HOST")
        .or_else(|_| std::env::var("GREENMAIL_HOST"))
        .unwrap_or_else(|_| "127.0.0.1".into());
    let port = |name, greenmail| setting(name, greenmail).parse().expect(name);
    // GreenMail logs in with the mailbox name, most servers with the address.
    let username = if std::env::var_os("MAIL_TEST_FULL_LOGIN").is_some() {
        me()
    } else {
        MAILBOX.with(std::cell::Cell::get).into()
    };
    AccountConfig {
        carddav: std::env::var("MAIL_TEST_CARDDAV_URL").ok(),
        caldav: std::env::var("MAIL_TEST_CALDAV_URL").ok(),
        auth: Default::default(),
        signature: String::new(),
        label: String::new(),
        name: "Me".into(),
        email: me(),
        username,
        imap: ServerConfig {
            host: host.clone(),
            port: port("MAIL_TEST_IMAP_PORT", "3143"),
            security: Security::None,
        },
        sieve: std::env::var("MAIL_TEST_SIEVE_PORT")
            .ok()
            .map(|p| ServerConfig {
                host: host.clone(),
                port: p.parse().expect("MAIL_TEST_SIEVE_PORT"),
                security: Security::None,
            }),
        smtp: ServerConfig {
            host,
            port: port("MAIL_TEST_SMTP_PORT", "3025"),
            security: Security::None,
        },
    }
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn add_send_sync_read_flag() {
    mailbox("add");
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));

    // A wrong password is rejected and nothing is saved.
    assert!(service.add_account(config(), "wrong".into()).await.is_err());
    assert!(service.accounts().unwrap().is_empty());

    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();

    let subject = format!("hello {}", std::process::id());
    service
        .send(
            account.id,
            Outgoing {
                to: vec![Address {
                    name: None,
                    email: me(),
                }],
                subject: subject.clone(),
                text: "First line\nSecond line".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    service.sync_account(account.id).await.unwrap();
    let folders = service.folders(account.id).unwrap();
    let inbox = folders
        .iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .expect("inbox");
    let msg = service
        .messages(inbox.id, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.subject == subject)
        .expect("sent message arrives in inbox");
    assert!(msg.unread);
    assert_eq!(
        msg.preview, "First line Second line",
        "inbox bodies are prefetched"
    );

    let body = service.body(msg.id).await.unwrap();
    assert!(body.text.contains("Second line"));

    // Flags go to the server: a fresh cache sees them after syncing.
    service.set_unread(msg.id, false).await.unwrap();
    service.set_flagged(msg.id, true).await.unwrap();

    let fresh = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let again = fresh.add_account(config(), "secret".into()).await.unwrap();
    fresh.sync_account(again.id).await.unwrap();
    let inbox = fresh
        .folders(again.id)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .unwrap();
    let seen = fresh
        .messages(inbox.id, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.subject == subject)
        .unwrap();
    assert!(!seen.unread && seen.flagged);

    // Removing the star reaches the server too.
    service.set_flagged(msg.id, false).await.unwrap();
    fresh.sync_account(again.id).await.unwrap();
    let unstarred = fresh
        .messages(inbox.id, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.subject == subject)
        .unwrap();
    assert!(!unstarred.flagged, "the star is removed on the server");

    // Archive creates the folder when missing and moves the message there.
    service
        .move_messages(&[msg.id], Destination::Archive)
        .await
        .unwrap();
    assert!(
        service
            .messages(inbox.id, 50)
            .unwrap()
            .iter()
            .all(|m| m.subject != subject)
    );
    service.sync_account(account.id).await.unwrap();
    let find = |role: FolderRole| {
        let folder = service
            .folders(account.id)
            .unwrap()
            .into_iter()
            .find(|f| f.role == Some(role));
        folder.and_then(|f| {
            service
                .messages(f.id, 50)
                .unwrap()
                .into_iter()
                .find(|m| m.subject == subject)
        })
    };
    let archived = find(FolderRole::Archive).expect("message is in Archive");

    // Delete moves to Trash when there is one, else removes for good.
    service.delete_messages(&[archived.id]).await.unwrap();
    service.sync_account(account.id).await.unwrap();
    assert!(find(FolderRole::Archive).is_none());
    if let Some(trashed) = find(FolderRole::Trash) {
        service.delete_messages(&[trashed.id]).await.unwrap();
        service.sync_account(account.id).await.unwrap();
        assert!(find(FolderRole::Trash).is_none());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn idle_pushes_new_mail() {
    mailbox("idle");
    use mail_core::events::Event;

    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    service.sync_account(account.id).await.unwrap();
    let mut events = service.subscribe();
    service.watch(account.id);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    let subject = format!("push {}", std::process::id());
    service
        .send(
            account.id,
            Outgoing {
                to: vec![Address {
                    name: None,
                    email: me(),
                }],
                subject: subject.clone(),
                text: "pushed".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let arrived = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let Ok(Event::NewMail(_, messages)) = events.recv().await
                && messages.iter().any(|m| m.subject == subject)
            {
                return;
            }
        }
    })
    .await;
    service.unwatch(account.id);
    assert!(arrived.is_ok(), "new mail was not pushed within 20 s");
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn drafts_save_replace_and_delete() {
    mailbox("drafts");
    // GreenMail starts with an INBOX only; a folder named Drafts is taken
    // for the drafts. Already there on a second run.
    let credential = mail_core::backend::Credential::Password("secret".into());
    let mut session = mail_core::backend::Connection::connect(&config(), &credential)
        .await
        .unwrap();
    let _ = session.create_folder("Drafts").await;
    session.logout().await;
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    service.sync_account(account.id).await.unwrap();
    let Some(drafts) = service
        .folders(account.id)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Drafts))
    else {
        panic!("no Drafts folder after creating one");
    };
    let id = format!("draft-{}@{}", std::process::id(), domain());
    let mut out = Outgoing {
        subject: "First".into(),
        text: "one".into(),
        ..Default::default()
    };
    service.save_draft(account.id, &out, &id).await.unwrap();
    out.subject = "Second".into();
    service.save_draft(account.id, &out, &id).await.unwrap();
    let saved: Vec<_> = service
        .messages(drafts.id, 50)
        .unwrap()
        .into_iter()
        .filter(|m| m.message_id.as_deref() == Some(id.as_str()))
        .collect();
    assert_eq!(saved.len(), 1, "saving again replaces the draft");
    assert_eq!(saved[0].subject, "Second");
    service.delete_draft(account.id, &id).await.unwrap();
    assert!(
        service
            .messages(drafts.id, 50)
            .unwrap()
            .iter()
            .all(|m| m.message_id.as_deref() != Some(id.as_str()))
    );
}

/// A unique subject for this run, so parallel tests and earlier runs on the
/// same server do not confuse each other.
fn unique(label: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        "{label} {} {}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

fn to_me(subject: &str) -> Outgoing {
    Outgoing {
        to: vec![Address {
            name: None,
            email: me(),
        }],
        subject: subject.to_owned(),
        text: format!("Body of {subject}"),
        ..Default::default()
    }
}

/// The account's inbox message with `subject`, after syncing. The list
/// shows one row per conversation, so replies are looked for inside them.
async fn find_in_inbox(
    service: &MailService,
    account: AccountId,
    subject: &str,
) -> Option<MessageSummary> {
    service.sync_account(account).await.expect("sync");
    let inbox = service
        .folders(account)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Inbox))?;
    let rows = service.messages(inbox.id, 2000).unwrap();
    if let Some(m) = rows.iter().find(|m| m.subject == subject) {
        return Some(m.clone());
    }
    rows.iter().find_map(|row| {
        service
            .conversation(row.id)
            .unwrap()
            .into_iter()
            .find(|m| m.subject == subject && m.folder_id == inbox.id)
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn outbox_sends_scheduled_mail() {
    mailbox("outbox");
    use mail_core::events::Event;
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    let mut events = service.subscribe();
    let subject = unique("scheduled");
    // Due a moment ago: the outbox sends it as soon as it runs.
    service
        .queue_message(
            account.id,
            &to_me(&subject),
            chrono::Utc::now() - chrono::Duration::seconds(1),
        )
        .unwrap();
    service.run_outbox();
    let sent = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let Ok(Event::OutboxSent(_, s)) = events.recv().await
                && s == subject
            {
                return;
            }
        }
    })
    .await;
    assert!(sent.is_ok(), "the outbox did not send the message");
    assert!(
        service
            .outbox()
            .unwrap()
            .iter()
            .all(|q| q.message.subject != subject)
    );
    assert!(
        find_in_inbox(&service, account.id, &subject)
            .await
            .is_some(),
        "the scheduled message arrived"
    );
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn sending_without_a_server_keeps_the_message() {
    mailbox("offline");
    let (service, account) = offline_service();
    let subject = unique("offline");
    let queued = service
        .send_or_queue(account.id, to_me(&subject))
        .await
        .unwrap();
    assert!(queued, "kept in the outbox instead of failing");
    let waiting = service.outbox().unwrap();
    let item = waiting
        .iter()
        .find(|q| q.message.subject == subject)
        .expect("in the outbox");
    assert_eq!(item.attempts, 1);
    assert!(item.last_error.is_some());
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn server_search_accepts_every_operator() {
    mailbox("search");
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    let subject = unique("searchable");
    service.send(account.id, to_me(&subject)).await.unwrap();
    assert!(
        find_in_inbox(&service, account.id, &subject)
            .await
            .is_some()
    );
    let word = subject.split(' ').next_back().unwrap().to_owned();
    let today = chrono::Local::now().date_naive();
    let tomorrow = today.succ_opt().unwrap();
    // Each becomes IMAP SEARCH criteria the server must accept.
    for query in [
        format!("subject:searchable {word}"),
        format!("from:{} {word}", me()),
        format!("to:{} is:unread {word}", me()),
        format!("{word} after:{today} before:{tomorrow}"),
        format!("\"Body of searchable\" -nothinglikethis {word}"),
        format!("in:inbox is:starred {word}"),
    ] {
        service
            .server_search(&query)
            .await
            .unwrap_or_else(|e| panic!("server refused `{query}`: {e}"));
    }
    let hits = service
        .search(&format!("subject:searchable {word}"), 10)
        .unwrap();
    assert!(hits.iter().any(|m| m.subject == subject));
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn invitation_answer_reaches_the_organizer() {
    mailbox("invite");
    use mail_core::calendar::{Method, PartStat};
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    let title = unique("Planning");
    let uid = format!("{}@test", title.replace(' ', "-"));
    let ics = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         DTSTART:20270105T100000Z\r\nDTEND:20270105T110000Z\r\nSUMMARY:{title}\r\n\
         ORGANIZER;CN=Me:mailto:{me}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:{me}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        me = me()
    );
    let mut invite = to_me(&title);
    invite.calendar = Some(ics);
    service.send(account.id, invite).await.unwrap();

    let message = find_in_inbox(&service, account.id, &title)
        .await
        .expect("invitation arrived");
    let body = service.body(message.id).await.unwrap();
    let parsed = body.invite.expect("invitation parsed");
    assert_eq!(parsed.method, Method::Request);
    assert_eq!(parsed.uid, uid);

    let filed = service
        .respond_to_invite(
            message.id,
            PartStat::Accepted,
            format!("Accepted: {title}"),
            "Me has accepted.".into(),
        )
        .await
        .unwrap();
    let answer = find_in_inbox(&service, account.id, &format!("Accepted: {title}"))
        .await
        .expect("the answer reached the organizer");
    let reply = service
        .body(answer.id)
        .await
        .unwrap()
        .invite
        .expect("the answer carries the iCalendar reply");
    assert_eq!(reply.method, Method::Reply);
    assert_eq!(reply.uid, uid);
    assert_eq!(reply.attendees[0].status, PartStat::Accepted);

    // With a calendar (CalDAV), the meeting is in it with the answer, and
    // declining takes it out again.
    let Ok(start) = std::env::var("MAIL_TEST_CALDAV_URL") else {
        return;
    };
    assert!(filed, "put in the calendar");
    let dav = mail_core::dav::Dav::new(
        &config().username,
        &mail_core::imap::Credential::Password("secret".into()),
    )
    .unwrap();
    let calendars = mail_core::caldav::calendars(&dav, &url::Url::parse(&start).unwrap())
        .await
        .unwrap();
    let stored = mail_core::caldav::find_event(&dav, &calendars, &uid)
        .await
        .unwrap()
        .expect("the meeting is in the calendar");
    let (_, _, event) = dav.request("GET", &stored.url, None, None).await.unwrap();
    let event = String::from_utf8(event).unwrap().replace("\r\n ", "");
    assert!(event.contains(&format!("SUMMARY:{title}")), "{event}");
    assert!(event.contains("PARTSTAT=ACCEPTED"), "{event}");
    assert!(!event.contains("METHOD:"), "{event}");

    let removed = service
        .respond_to_invite(
            message.id,
            PartStat::Declined,
            format!("Declined: {title}"),
            "Me has declined.".into(),
        )
        .await
        .unwrap();
    assert!(removed, "taken out of the calendar");
    assert!(
        mail_core::caldav::find_event(&dav, &calendars, &uid)
            .await
            .unwrap()
            .is_none()
    );

    // Accepted again, then cancelled: a cancellation from someone else
    // is refused, the organizer's takes the meeting out.
    assert!(
        service
            .respond_to_invite(
                message.id,
                PartStat::Accepted,
                format!("Accepted again: {title}"),
                "Me has accepted.".into(),
            )
            .await
            .unwrap()
    );
    let cancel = |organizer: &str, subject: &str| {
        let mut out = to_me(subject);
        out.calendar = Some(format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:CANCEL\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
             SEQUENCE:1\r\nDTSTART:20270105T100000Z\r\nSUMMARY:{title}\r\nSTATUS:CANCELLED\r\n\
             ORGANIZER:mailto:{organizer}\r\nATTENDEE:mailto:{me}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            me = me()
        ));
        out
    };
    for (organizer, subject) in [
        ("mallory@example.net", format!("Spoofed: {title}")),
        (me().as_str(), format!("Cancelled: {title}")),
    ] {
        service
            .send(account.id, cancel(organizer, &subject))
            .await
            .unwrap();
    }
    let spoofed = find_in_inbox(&service, account.id, &format!("Spoofed: {title}"))
        .await
        .unwrap();
    service.body(spoofed.id).await.unwrap();
    assert!(
        service.remove_cancelled_meeting(spoofed.id).await.is_err(),
        "not from the organizer"
    );
    assert!(
        mail_core::caldav::find_event(&dav, &calendars, &uid)
            .await
            .unwrap()
            .is_some()
    );
    let cancelled = find_in_inbox(&service, account.id, &format!("Cancelled: {title}"))
        .await
        .unwrap();
    service.body(cancelled.id).await.unwrap();
    assert!(
        service
            .remove_cancelled_meeting(cancelled.id)
            .await
            .unwrap()
    );
    assert!(
        mail_core::caldav::find_event(&dav, &calendars, &uid)
            .await
            .unwrap()
            .is_none()
    );
}

/// The agenda lists the coming days' events from the account's calendar,
/// recurring ones once a day, cancelled ones not at all.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a Stalwart server"]
async fn the_agenda_shows_the_coming_days() {
    let Ok(start) = std::env::var("MAIL_TEST_CALDAV_URL") else {
        return;
    };
    mailbox("me");
    let (s, a) = new_service().await;
    let dav = mail_core::dav::Dav::new(
        &config().username,
        &mail_core::imap::Credential::Password("secret".into()),
    )
    .unwrap();
    let calendars = mail_core::caldav::calendars(&dav, &url::Url::parse(&start).unwrap())
        .await
        .unwrap();
    let calendar = calendars.first().expect("a calendar");
    let tag = uniq("agenda").replace(' ', "-");
    let now = chrono::Utc::now();
    let stamp = |t: chrono::DateTime<chrono::Utc>| t.format("%Y%m%dT%H%M%SZ").to_string();
    let event = |uid: &str, summary: &str, start, extra: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:test\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
             DTSTAMP:{}\r\nDTSTART:{}\r\nDURATION:PT30M\r\nSUMMARY:{summary}\r\n{extra}\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
            stamp(now),
            stamp(start)
        )
    };
    let hour = chrono::Duration::hours(1);
    for (name, body) in [
        (
            "daily",
            event(
                &format!("{tag}-daily"),
                &format!("Standup {tag}"),
                now + hour,
                "RRULE:FREQ=DAILY;COUNT=5\r\n",
            ),
        ),
        (
            "once",
            event(
                &format!("{tag}-once"),
                &format!("Lunch {tag}"),
                now + hour * 2,
                "",
            ),
        ),
        (
            "off",
            event(
                &format!("{tag}-off"),
                &format!("Off {tag}"),
                now + hour * 3,
                "STATUS:CANCELLED\r\n",
            ),
        ),
    ] {
        let url = calendar.join(&format!("{tag}-{name}.ics")).unwrap();
        let (_, status, _) = dav
            .request("PUT", &url, None, Some(("text/calendar", body)))
            .await
            .unwrap();
        assert!(status.is_success(), "{status}");
    }

    let items = s
        .agenda(now, now + chrono::Duration::days(3))
        .await
        .unwrap();
    let mine: Vec<_> = items.iter().filter(|i| i.summary.ends_with(&tag)).collect();
    let standups = mine
        .iter()
        .filter(|i| i.summary.starts_with("Standup"))
        .count();
    assert_eq!(standups, 3, "one a day: {mine:?}");
    assert!(mine.iter().any(|i| i.summary.starts_with("Lunch")));
    assert!(!mine.iter().any(|i| i.summary.starts_with("Off")));
    assert!(mine.iter().all(|i| i.account == a));
    assert!(
        mine.windows(2).all(|w| w[0].span().0 <= w[1].span().0),
        "in order"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn older_mail_is_downloaded_when_asked() {
    mailbox("older");
    // More than the newest-300 window a first sync fetches.
    let sender = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let me = sender.add_account(config(), "secret".into()).await.unwrap();
    for i in 0..310 {
        sender
            .send(me.id, to_me(&unique(&format!("bulk {i}"))))
            .await
            .unwrap();
    }

    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    let cached = |service: &MailService| {
        let inbox = service
            .folders(account.id)
            .unwrap()
            .into_iter()
            .find(|f| f.role == Some(FolderRole::Inbox))
            .unwrap();
        service.messages(inbox.id, 100_000).unwrap().len()
    };
    service.sync_account(account.id).await.unwrap();
    let window = cached(&service);
    assert!(
        window <= 300,
        "a first sync fetches the newest only, got {window}"
    );
    let inbox = service
        .folders(account.id)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .unwrap();
    service
        .set_folder_offline(
            inbox.id,
            mail_core::models::Offline {
                keep: mail_core::models::Keep::All,
                bodies: true,
            },
        )
        .unwrap();
    service.sync_account(account.id).await.unwrap();
    let all = cached(&service);
    assert!(all >= 310, "older mail was downloaded: {window} -> {all}");
    // Bodies too, newest first, some hundreds per sync.
    let messages = service.messages(inbox.id, 100_000).unwrap();
    let with_body = messages
        .iter()
        .filter(|m| service.cached_body(m.id).unwrap().is_some())
        .count();
    assert!(with_body >= 300, "bodies kept offline: {with_body}");
}

/// A TCP relay to the test server that can be cut, as when the network
/// goes away: connections through it close, and new ones are refused.
struct Relay {
    port: u16,
    tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Relay {
    async fn start(to: (String, u16), port: u16) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
        let inner = tasks.clone();
        let accept = tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let to = to.clone();
                inner.lock().unwrap().push(tokio::spawn(async move {
                    if let Ok(mut server) = tokio::net::TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                }));
            }
        });
        tasks.lock().unwrap().push(accept);
        Self { port, tasks }
    }

    /// The network goes away.
    fn cut(&self) {
        for task in self.tasks.lock().unwrap().drain(..) {
            task.abort();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn changes_made_offline_reach_the_server_later() {
    mailbox("queued");
    let (sender, me) = new_service().await;
    let keep = uniq("starred offline");
    let gone = uniq("deleted offline");
    for subject in [&keep, &gone] {
        sender.send(me, to_me(subject)).await.unwrap();
    }
    // Delivered before the relay is in the way.
    assert!(find_in_inbox(&sender, me, &gone).await.is_some());

    let mut through = config();
    let server = (through.imap.host.clone(), through.imap.port);
    let relay = Relay::start(server.clone(), 0).await;
    through.imap.host = "127.0.0.1".into();
    through.imap.port = relay.port;
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service.add_account(through, "secret".into()).await.unwrap();
    service.sync_account(account.id).await.unwrap();
    let inbox = service
        .folders(account.id)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .unwrap();
    let find = |subject: &str| {
        service
            .messages(inbox.id, 1000)
            .unwrap()
            .into_iter()
            .find(|m| m.subject == subject)
    };
    let starred = find(&keep).expect("synced");
    let deleted = find(&gone).expect("synced");

    relay.cut();
    service
        .set_flagged(starred.id, true)
        .await
        .expect("kept for later, not an error");
    service
        .delete_messages(&[deleted.id])
        .await
        .expect("kept for later, not an error");
    assert!(find(&gone).is_none(), "gone from the list at once");
    assert_eq!(service.pending_count().unwrap(), 2);
    // Still offline: a sync fails and the changes keep waiting.
    assert!(service.sync_account(account.id).await.is_err());
    assert_eq!(service.pending_count().unwrap(), 2);
    assert!(
        find(&gone).is_none(),
        "a failed sync does not bring it back"
    );

    // Back online: a fresh view of the server shows both changes.
    let _relay = Relay::start(server, relay.port).await;
    service.sync_account(account.id).await.unwrap();
    assert_eq!(service.pending_count().unwrap(), 0);
    let (fresh, a) = new_service().await;
    fresh.sync_account(a).await.unwrap();
    let on_server = |subject: &str| {
        let inbox = fresh
            .folders(a)
            .unwrap()
            .into_iter()
            .find(|f| f.role == Some(FolderRole::Inbox))
            .unwrap();
        fresh
            .messages(inbox.id, 1000)
            .unwrap()
            .into_iter()
            .find(|m| m.subject == subject)
    };
    assert!(
        on_server(&keep).expect("still there").flagged,
        "starred on the server"
    );
    assert!(on_server(&gone).is_none(), "deleted on the server");
}

// Edge cases: non-English text, attachments, changes made by another
// email app, sending once back online, reply threading.

fn uniq(l: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        "{l} {} {}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}
/// A service with an account whose SMTP server is down ("no network"). Saved
/// straight into the cache, as adding it would check the login.
fn offline_service() -> (MailService, mail_core::models::Account) {
    use mail_core::secrets::SecretStore;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let mut offline = config();
    offline.smtp.port = port;
    let db = Db::in_memory().unwrap();
    let account = db.insert_account(&offline).unwrap();
    let secrets = MemoryStore::default();
    secrets.set(account.id, "secret").unwrap();
    (MailService::with_db(db, Arc::new(secrets)), account)
}

async fn new_service() -> (MailService, AccountId) {
    let s = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let a = s.add_account(config(), "secret".into()).await.unwrap();
    (s, a.id)
}
fn to_me_named(subject: &str, text: &str) -> Outgoing {
    Outgoing {
        to: vec![Address {
            name: Some("Ünïcødé Ñame 🦀".into()),
            email: me(),
        }],
        subject: subject.into(),
        text: text.into(),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn unicode_round_trip_and_search() {
    mailbox("unicode");
    let (s, a) = new_service().await;
    let subject = uniq("Grüße 🚀 日本語 crème brûlée");
    s.send(
        a,
        to_me_named(&subject, "Zeile eins — naïve café 🙂\nलाइन दो"),
    )
    .await
    .unwrap();
    let m = find_in_inbox(&s, a, &subject)
        .await
        .expect("unicode subject arrives intact");
    assert_eq!(
        m.to[0].name.as_deref(),
        Some("Ünïcødé Ñame 🦀"),
        "display name intact: {:?}",
        m.to
    );
    let body = s.body(m.id).await.unwrap();
    assert!(
        body.text.contains("naïve café 🙂") && body.text.contains("लाइन दो"),
        "body: {:?}",
        body.text
    );
    s.server_search("brûlée")
        .await
        .expect("non-ASCII server search accepted");
    assert!(
        s.search("brûlée", 50)
            .unwrap()
            .iter()
            .any(|x| x.subject == subject),
        "local search finds accents"
    );
    assert!(
        s.search("日本語", 50)
            .unwrap()
            .iter()
            .any(|x| x.subject == subject),
        "local search finds CJK"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn attachments_round_trip() {
    mailbox("attach");
    let (s, a) = new_service().await;
    let subject = uniq("with files");
    let binary: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    let mut out = to_me_named(&subject, "see attached");
    out.attachments = vec![
        OutgoingAttachment {
            name: "my report é.pdf".into(),
            mime_type: "application/pdf".into(),
            data: Arc::new(binary.clone()),
        },
        OutgoingAttachment {
            name: "notes.txt".into(),
            mime_type: "text/plain".into(),
            data: Arc::new(b"plain\r\ntext\n".to_vec()),
        },
    ];
    s.send(a, out).await.unwrap();
    let m = find_in_inbox(&s, a, &subject).await.expect("arrives");
    let body = s.body(m.id).await.unwrap();
    let names: Vec<&str> = body.attachments.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["my report é.pdf", "notes.txt"], "attachment names");
    let (name, mime, bytes) = s.attachment(m.id, 0).unwrap();
    assert_eq!(
        (name.as_str(), mime.as_str()),
        ("my report é.pdf", "application/pdf")
    );
    assert_eq!(bytes, binary, "binary attachment intact");
    let (_, _, text) = s.attachment(m.id, 1).unwrap();
    assert!(
        String::from_utf8_lossy(&text).contains("plain"),
        "text attachment"
    );
    assert!(m.has_attachments, "list marks it as having attachments");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn changes_by_another_client_are_picked_up() {
    mailbox("others");
    let (s, a) = new_service().await;
    let subject = uniq("other client");
    s.send(a, to_me_named(&subject, "x")).await.unwrap();
    let mine = find_in_inbox(&s, a, &subject).await.expect("arrives");
    assert!(mine.unread);
    // Another app marks it read and starred.
    let (other, b) = new_service().await;
    let theirs = find_in_inbox(&other, b, &subject).await.unwrap();
    other.set_unread(theirs.id, false).await.unwrap();
    other.set_flagged(theirs.id, true).await.unwrap();
    let again = find_in_inbox(&s, a, &subject).await.unwrap();
    assert!(
        !again.unread && again.flagged,
        "flags from another client: unread={} flagged={}",
        again.unread,
        again.flagged
    );
    // Another app deletes it.
    other.delete_messages(&[theirs.id]).await.unwrap();
    assert!(
        find_in_inbox(&s, a, &subject).await.is_none(),
        "deleted elsewhere: gone here too"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn outbox_message_goes_out_once_the_server_is_back() {
    mailbox("online");
    use mail_core::events::Event;
    let (s, account) = offline_service();
    let a = account.id;
    let subject = uniq("queued while offline");
    assert!(
        s.send_or_queue(a, to_me_named(&subject, "later"))
            .await
            .unwrap()
    );
    // The server is reachable again.
    s.update_account(a, config(), None, account.color)
        .await
        .unwrap();
    let mut events = s.subscribe();
    s.run_outbox();
    let id = s
        .outbox()
        .unwrap()
        .iter()
        .find(|q| q.message.subject == subject)
        .unwrap()
        .id;
    s.send_queued_now(id).unwrap();
    let sent = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let Ok(Event::OutboxSent(_, x)) = events.recv().await
                && x == subject
            {
                return;
            }
        }
    })
    .await;
    assert!(sent.is_ok(), "sent once back online");
    assert!(find_in_inbox(&s, a, &subject).await.is_some(), "arrived");
    assert!(
        s.outbox()
            .unwrap()
            .iter()
            .all(|q| q.message.subject != subject),
        "outbox emptied"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn replies_join_the_conversation_and_bulk_read() {
    mailbox("replies");
    let (s, a) = new_service().await;
    let subject = uniq("thread");
    s.send(a, to_me_named(&subject, "first")).await.unwrap();
    let first = find_in_inbox(&s, a, &subject).await.expect("first");
    let mid = first.message_id.clone().expect("message id");
    let mut reply = to_me_named(&format!("Re: {subject}"), "second");
    reply.in_reply_to = Some(mid.clone());
    reply.references = vec![mid];
    s.send(a, reply).await.unwrap();
    let second = find_in_inbox(&s, a, &format!("Re: {subject}"))
        .await
        .expect("reply");
    let conv = s.conversation(second.id).unwrap();
    assert!(
        conv.iter().any(|m| m.id == first.id) && conv.iter().any(|m| m.id == second.id),
        "both in one conversation: {:?}",
        conv.iter().map(|m| &m.subject).collect::<Vec<_>>()
    );
    s.set_unread_many(&[first.id, second.id], false)
        .await
        .unwrap();
    let (fresh, b) = new_service().await;
    let latest = find_in_inbox(&fresh, b, &format!("Re: {subject}"))
        .await
        .unwrap();
    let thread = fresh.conversation(latest.id).unwrap();
    assert_eq!(thread.len(), 2);
    assert!(
        thread.iter().all(|m| !m.unread),
        "bulk read reached the server"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn folders_can_be_renamed_and_deleted_but_not_system_ones() {
    mailbox("folders");
    let cfg = config();
    let credential = mail_core::backend::Credential::Password("secret".into());
    let mut session = mail_core::backend::Connection::connect(&cfg, &credential)
        .await
        .unwrap();
    session.create_folder("Receipts").await.unwrap();
    session.logout().await;

    let (s, a) = new_service().await;
    s.sync_account(a).await.unwrap();
    let folders = s.folders(a).unwrap();
    let receipts = folders
        .iter()
        .find(|f| f.path == "Receipts")
        .expect("the new folder is listed");
    let inbox = folders
        .iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .unwrap();

    assert!(
        s.delete_folder(inbox.id).await.is_err(),
        "the inbox cannot be deleted"
    );
    assert!(
        s.rename_folder(inbox.id, "Post").await.is_err(),
        "nor renamed"
    );

    // Renamed, it keeps its place here, also after a sync.
    let kept = |name: &str| {
        let folders = s.folders(a).unwrap();
        assert!(!folders.iter().any(|f| f.path == "Receipts"), "{name}");
        let folder = folders.iter().find(|f| f.name == name).expect("renamed");
        assert_eq!(folder.id, receipts.id);
        assert_eq!(folder.color, Some([1, 2, 3]));
    };
    s.set_folder_color(receipts.id, Some([1, 2, 3])).unwrap();
    s.rename_folder(receipts.id, "Bücher & Belege")
        .await
        .unwrap();
    kept("Bücher & Belege");
    s.sync_account(a).await.unwrap();
    kept("Bücher & Belege");

    s.delete_folder(receipts.id).await.unwrap();
    let gone = || !s.folders(a).unwrap().iter().any(|f| f.id == receipts.id);
    assert!(gone(), "the folder is gone locally");
    s.sync_account(a).await.unwrap();
    let names: Vec<_> = s.folders(a).unwrap().into_iter().map(|f| f.name).collect();
    assert!(
        !names.iter().any(|n| n == "Bücher & Belege"),
        "and on the server: {names:?}"
    );
}

/// A blocked sender's mail goes to Junk: what is in the inbox at once
/// (Junk is made when the server has none), and new mail as it arrives,
/// without a new-mail notice.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn blocked_senders_mail_goes_to_junk() {
    use mail_core::events::Event;
    mailbox("blocking");
    let (s, a) = new_service().await;
    let before = uniq("before blocking");
    s.send(a, to_me(&before)).await.unwrap();
    assert!(find_in_inbox(&s, a, &before).await.is_some());

    // Blocking moves the sender's inbox mail (here: our own) to Junk.
    let moved = s.block_sender(&me()).await.unwrap();
    assert!(moved >= 1, "moved {moved}");
    s.sync_account(a).await.unwrap();
    let junk = s
        .folders(a)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Junk))
        .expect("a Junk folder");
    let in_junk = |subject: &str| {
        s.messages(junk.id, 200)
            .unwrap()
            .iter()
            .any(|m| m.subject == subject)
    };
    assert!(in_junk(&before));
    assert!(find_in_inbox(&s, a, &before).await.is_none());

    // New mail from them is moved as it arrives, and announces nothing.
    let mut events = s.subscribe();
    let after = uniq("after blocking");
    s.send(a, to_me(&after)).await.unwrap();
    let mut announced = false;
    for _ in 0..20 {
        s.sync_account(a).await.unwrap();
        while let Ok(event) = events.try_recv() {
            if let Event::NewMail(_, messages) = event {
                announced |= messages.iter().any(|m| m.subject == after);
            }
        }
        if in_junk(&after) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(in_junk(&after), "new mail reached Junk");
    assert!(!announced, "no new-mail notice for a blocked sender");

    // Unblocked, their mail stays in the inbox again.
    s.unblock_sender(&me()).unwrap();
    assert!(s.blocked_senders().unwrap().is_empty());
    // The server's filter forgets them too, so a later run on the same
    // server starts clean.
    s.sync_filters().await;
}

/// Blocking a sender writes Postnova's Sieve script on the server, which
/// then files their mail in Junk by itself: another client, without the
/// app's own rule, finds it there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a Stalwart server"]
async fn blocked_senders_are_filtered_on_the_server() {
    if std::env::var_os("MAIL_TEST_SIEVE_PORT").is_none() {
        return;
    }
    mailbox("sieve");
    let (s, a) = new_service().await;
    s.block_sender(&me()).await.unwrap();
    let results = s.sync_filters().await;
    assert!(
        matches!(results[..], [(_, Ok(mail_core::sieve::Installed::Active))]),
        "the script is active: {results:?}"
    );

    let subject = uniq("filtered by the server");
    s.send(a, to_me_named(&subject, "x")).await.unwrap();
    let (other, b) = new_service().await;
    let mut in_junk = false;
    for _ in 0..20 {
        other.sync_account(b).await.unwrap();
        let junk = other
            .folders(b)
            .unwrap()
            .into_iter()
            .find(|f| f.role == Some(FolderRole::Junk))
            .expect("a Junk folder");
        if other
            .messages(junk.id, 200)
            .unwrap()
            .iter()
            .any(|m| m.subject == subject)
        {
            in_junk = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(in_junk, "the server filed it in Junk");
    assert!(find_in_inbox(&other, b, &subject).await.is_none());

    // Unblocking empties the script: mail reaches the inbox again.
    s.unblock_sender(&me()).unwrap();
    s.sync_filters().await;
    let subject = uniq("let through again");
    s.send(a, to_me_named(&subject, "x")).await.unwrap();
    let mut arrived = false;
    for _ in 0..20 {
        if find_in_inbox(&other, b, &subject).await.is_some() {
            arrived = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(arrived, "unblocked mail reaches the inbox");
}

/// A rule moves new mail as it arrives, once: put back into the inbox, it
/// stays. Where the server takes filters it does the sorting itself, which
/// another client without the rule sees.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn rules_sort_new_mail_once() {
    use mail_core::models::{Rule, RuleField};
    use mail_core::service::Destination;
    let on_server = std::env::var_os("MAIL_TEST_SIEVE_PORT").is_some();
    mailbox("rules");
    let (s, a) = new_service().await;
    let plain = uniq("Rules");
    let credential = mail_core::backend::Credential::Password("secret".into());
    let mut session = mail_core::backend::Connection::connect(&config(), &credential)
        .await
        .unwrap();
    session.create_folder(&plain).await.unwrap();
    session.logout().await;
    s.sync_account(a).await.unwrap();
    let folder = s
        .folders(a)
        .unwrap()
        .into_iter()
        .find(|f| f.name == plain)
        .expect("the folder made")
        .id;
    // A name that IMAP and Sieve write differently.
    let name = uniq("Käufe");
    s.rename_folder(folder, &name).await.unwrap();
    let word = uniq("receipt");
    let old = format!("old {word}");
    s.send(a, to_me(&old)).await.unwrap();
    assert!(find_in_inbox(&s, a, &old).await.is_some());

    s.save_rule(&Rule {
        account_id: a,
        field: RuleField::Subject,
        text: word.to_uppercase(),
        moves: true,
        folder: Some(folder),
        mark_read: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let rule = s.rules().unwrap().remove(0).id;

    let new = format!("new {word}");
    s.send(a, to_me(&new)).await.unwrap();
    let sorted = |subject: String| {
        let s = s.clone();
        async move {
            for _ in 0..20 {
                s.sync_account(a).await.unwrap();
                let messages = s.messages(folder, 200).unwrap();
                if let Some(m) = messages.into_iter().find(|m| m.subject == subject) {
                    return Some(m);
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            None
        }
    };
    let moved = sorted(new.clone()).await.expect("the new mail was moved");
    assert!(!moved.unread, "and marked read");
    assert!(find_in_inbox(&s, a, &new).await.is_none());
    // Mail from before the rule is left alone.
    assert!(find_in_inbox(&s, a, &old).await.is_some());

    // Back in the inbox, and unread: it stays.
    s.set_unread_many(&[moved.id], true).await.unwrap();
    s.move_messages(&[moved.id], Destination::Inbox)
        .await
        .unwrap();
    for _ in 0..3 {
        s.sync_account(a).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    assert!(find_in_inbox(&s, a, &new).await.is_some(), "put back");

    // Run on the inbox: both, once the user asks for it.
    let matches = s.rule_matches(rule).unwrap();
    assert_eq!(matches.len(), 2);
    s.run_rule(rule, &matches).await.unwrap();
    assert!(s.rule_matches(rule).unwrap().is_empty());
    assert!(sorted(old).await.is_some());

    if on_server {
        // Another client has no rule: the server did it.
        let subject = format!("closed {word}");
        let (other, b) = new_service().await;
        s.send(a, to_me(&subject)).await.unwrap();
        other.sync_account(b).await.unwrap();
        let there = other
            .folders(b)
            .unwrap()
            .into_iter()
            .find(|f| f.name == name)
            .expect("the folder")
            .id;
        let mut found = false;
        for _ in 0..20 {
            other.sync_account(b).await.unwrap();
            let messages = other.messages(there, 200).unwrap();
            if messages.iter().any(|m| m.subject == subject && !m.unread) {
                found = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        assert!(found, "sorted by the server");
    }
    s.delete_rule(rule).await.unwrap();
}

/// Contacts from the account's address book (CardDAV) are suggested when
/// writing, and follow changes made by another app.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a Stalwart server"]
async fn address_book_contacts_are_suggested() {
    use mail_core::carddav;
    use mail_core::dav::Dav;
    let Ok(start) = std::env::var("MAIL_TEST_CARDDAV_URL") else {
        return;
    };
    mailbox("me");
    let (s, a) = new_service().await;

    // Another app adds a card to the address book.
    let other = Dav::new(
        &config().username,
        &mail_core::imap::Credential::Password("secret".into()),
    )
    .unwrap();
    let books = carddav::address_books(&other, &url::Url::parse(&start).unwrap())
        .await
        .unwrap();
    let book = books.first().expect("an address book");
    let tag = uniq("card").replace(' ', "-");
    let card = book.join(&format!("{tag}.vcf")).unwrap();
    let put = |email: &str| {
        format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{tag}\r\nFN:Ada {tag}\r\nEMAIL:{email}\r\n\
             PHOTO;ENCODING=b;TYPE=PNG:UE5HREFUQQ==\r\nEND:VCARD\r\n"
        )
    };
    let first = format!("{tag}@analytical.example");
    let (_, status, _) = other
        .request("PUT", &card, None, Some(("text/vcard", put(&first))))
        .await
        .unwrap();
    assert!(status.is_success(), "{status}");

    s.sync_contacts(a).await.unwrap();
    let found = s.contacts(&tag, 5).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].email, first);
    assert_eq!(
        found[0].name.as_deref(),
        Some(format!("Ada {tag}").as_str())
    );
    assert_eq!(
        s.contact_photo(&first).unwrap().as_deref(),
        Some(&b"PNGDATA"[..]),
        "the card's photo"
    );

    // Changed elsewhere: only what changed is fetched, and the old
    // address goes.
    let second = format!("{tag}@engine.example");
    other
        .request("PUT", &card, None, Some(("text/vcard", put(&second))))
        .await
        .unwrap();
    assert_eq!(s.sync_contacts(a).await.unwrap(), 1, "one card changed");
    let found = s.contacts(&tag, 5).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].email, second);

    // Deleted elsewhere: gone here too.
    other.request("DELETE", &card, None, None).await.unwrap();
    s.sync_contacts(a).await.unwrap();
    assert!(s.contacts(&tag, 5).unwrap().is_empty());

    // Editing the account (the form has no CardDAV field) keeps the setting.
    let account = s
        .accounts()
        .unwrap()
        .into_iter()
        .find(|x| x.id == a)
        .unwrap();
    let mut edited = config();
    edited.carddav = None;
    s.update_account(a, edited, None, account.color)
        .await
        .unwrap();
    let account = s
        .accounts()
        .unwrap()
        .into_iter()
        .find(|x| x.id == a)
        .unwrap();
    assert_eq!(account.config.carddav.as_deref(), Some(start.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn a_bridge_on_this_computer_is_trusted() {
    // GreenMail's TLS ports have a self-signed certificate, as Proton Mail
    // Bridge does. Not on other test servers, which run elsewhere.
    if std::env::var_os("MAIL_TEST_DOMAIN").is_some() {
        return;
    }
    mailbox("bridge");
    let mut bridge = config();
    bridge.imap = ServerConfig {
        host: "127.0.0.1".into(),
        port: 3993,
        security: Security::Tls,
    };
    bridge.smtp = ServerConfig {
        host: "127.0.0.1".into(),
        port: 3465,
        security: Security::Tls,
    };
    let s = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let a = s
        .add_account(bridge, "secret".into())
        .await
        .expect("a self-signed certificate on 127.0.0.1 is taken");
    let subject = uniq("through the bridge");
    s.send(a.id, to_me(&subject)).await.expect("sent over TLS");
    assert!(find_in_inbox(&s, a.id, &subject).await.is_some());
}
