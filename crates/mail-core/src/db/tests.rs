// SPDX-License-Identifier: GPL-3.0-only

use super::*;
use crate::config::guess_config;

fn msg(uid: u32, hours_ago: i64, unread: bool) -> NewMessage {
    NewMessage {
        uid,
        message_id: Some(format!("{uid}@test")),
        thread_key: Some(format!("{uid}@test")),
        references: vec![],
        subject: format!("Message {uid}"),
        from: Address {
            name: Some("Ada".into()),
            email: "ada@example.org".into(),
        },
        to: vec![],
        cc: vec![],
        date: Utc::now() - chrono::Duration::hours(hours_ago),
        unread,
        flagged: false,
        answered: false,
        has_attachments: false,
        labels: vec![],
    }
}

#[test]
fn a_message_finds_its_references_by_index() {
    // Removing an account deletes each of its messages' references;
    // without the index each one looked through all of them.
    let db = Db::in_memory().unwrap();
    let plan: Vec<String> = db
        .conn
        .prepare("EXPLAIN QUERY PLAN DELETE FROM refs WHERE message_id = 1")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter().any(|p| p.contains("refs_by_message")),
        "{plan:?}"
    );
}

#[test]
fn threading_a_new_message_looks_up_by_index() {
    let db = Db::in_memory().unwrap();
    let sql = format!("EXPLAIN QUERY PLAN {}", super::thread_lookup(2));
    let plan: Vec<String> = db
        .conn
        .prepare(&sql)
        .unwrap()
        .query_map(rusqlite::params![1, "a", "b", "a", "b", "a", "b"], |r| {
            r.get::<_, String>(3)
        })
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    for index in ["messages_by_lower_id", "messages_by_thread", "refs_by_ref"] {
        assert!(plan.iter().any(|p| p.contains(index)), "{index}: {plan:?}");
    }
    // Not every message of a folder (or account) one by one.
    assert!(
        !plan
            .iter()
            .any(|p| p.starts_with("SCAN m") || p.contains("(folder_id=?)")),
        "{plan:?}"
    );
}

#[test]
fn account_label_and_colour_are_saved() {
    let (db, account, _) = setup();
    assert_eq!(account.title(), "Me");
    let mut config = account.config.clone();
    config.label = "Work".into();
    db.update_account_config(account.id, &config).unwrap();
    db.set_account_color(account.id, ACCOUNT_COLORS[3]).unwrap();
    let saved = db.account(account.id).unwrap();
    assert_eq!(saved.title(), "Work");
    assert_eq!(saved.color, ACCOUNT_COLORS[3]);
}

fn setup() -> (Db, Account, FolderId) {
    let mut db = Db::in_memory().unwrap();
    let account = db
        .insert_account(&guess_config("Me", "me@example.org"))
        .unwrap();
    db.replace_folders(
        account.id,
        &[
            ("INBOX".into(), "INBOX".into(), Some(FolderRole::Inbox)),
            ("Sent".into(), "Sent".into(), Some(FolderRole::Sent)),
            ("Projects".into(), "Projects".into(), None),
        ],
    )
    .unwrap();
    let inbox = db
        .folder_by_role(account.id, FolderRole::Inbox)
        .unwrap()
        .unwrap()
        .id;
    (db, account, inbox)
}

#[test]
fn accounts_round_trip() {
    let (db, account, _) = setup();
    assert_eq!(db.accounts().unwrap(), vec![account.clone()]);
    assert_eq!(
        db.account(account.id).unwrap().config.email,
        "me@example.org"
    );
}

#[test]
fn folders_sorted_by_role_and_pruned() {
    let (mut db, account, inbox) = setup();
    let names: Vec<_> = db
        .folders(account.id)
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert_eq!(names, ["INBOX", "Sent", "Projects"]);

    db.replace_folders(
        account.id,
        &[("INBOX".into(), "INBOX".into(), Some(FolderRole::Inbox))],
    )
    .unwrap();
    let folders = db.folders(account.id).unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].id, inbox, "existing folder keeps its id");
}

#[test]
fn folder_colour_is_kept_across_syncs() {
    let (mut db, account, inbox) = setup();
    assert_eq!(db.folder(inbox).unwrap().color, None);
    db.set_folder_color(inbox, Some([0x12, 0xab, 0xef]))
        .unwrap();
    assert_eq!(db.folder(inbox).unwrap().color, Some([0x12, 0xab, 0xef]));
    // The next folder sync updates names and roles, not colours.
    db.replace_folders(
        account.id,
        &[("INBOX".into(), "Inbox".into(), Some(FolderRole::Inbox))],
    )
    .unwrap();
    assert_eq!(db.folder(inbox).unwrap().color, Some([0x12, 0xab, 0xef]));
    db.set_folder_color(inbox, None).unwrap();
    assert_eq!(db.folder(inbox).unwrap().color, None);
}

#[test]
fn favourites_keep_their_order_across_accounts_and_syncs() {
    let (mut db, account, inbox) = setup();
    let other = db
        .insert_account(&guess_config("Me", "me@work.example"))
        .unwrap();
    db.replace_folders(other.id, &[("Invoices".into(), "Invoices".into(), None)])
        .unwrap();
    let invoices = db.folders(other.id).unwrap()[0].id;
    let place = |db: &Db, id| db.folder(id).unwrap().favourite;
    assert_eq!(place(&db, inbox), None);

    db.set_favourites(&[invoices, inbox]).unwrap();
    assert_eq!(
        (place(&db, invoices), place(&db, inbox)),
        (Some(0), Some(1))
    );
    // The next folder sync leaves them; one listing shows them too.
    db.replace_folders(
        account.id,
        &[("INBOX".into(), "Inbox".into(), Some(FolderRole::Inbox))],
    )
    .unwrap();
    assert_eq!(db.folders(account.id).unwrap()[0].favourite, Some(1));

    db.set_favourites(&[inbox]).unwrap();
    assert_eq!((place(&db, invoices), place(&db, inbox)), (None, Some(0)));

    // A folder made after a favourite was deleted can get its id, not its
    // place.
    db.set_favourites(&[invoices]).unwrap();
    db.replace_folders(other.id, &[]).unwrap();
    db.replace_folders(other.id, &[("New".into(), "New".into(), None)])
        .unwrap();
    assert_eq!(db.folders(other.id).unwrap()[0].favourite, None);
    // Ids of folders that are gone do no harm.
    db.set_favourites(&[9999, inbox]).unwrap();
    assert_eq!(place(&db, inbox), Some(1));
}

#[test]
fn messages_newest_first_with_unread_count() {
    let (mut db, _, inbox) = setup();
    db.insert_messages(inbox, &[msg(1, 5, true), msg(2, 1, true), msg(3, 3, false)])
        .unwrap();
    let uids: Vec<_> = db
        .messages(inbox, 10)
        .unwrap()
        .into_iter()
        .map(|m| m.uid)
        .collect();
    assert_eq!(uids, [2, 3, 1]);
    assert_eq!(db.folder(inbox).unwrap().unread, 2);
    assert_eq!(db.max_uid(inbox).unwrap(), Some(3));
    assert_eq!(db.unified_inbox(10).unwrap().len(), 3);
}

#[test]
fn a_new_database_has_its_own_keyring_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite3");
    let name = Db::open(&path).unwrap().keyring_name().unwrap();
    assert_eq!(name.len(), 16);
    assert!(name.chars().all(|c| c.is_ascii_hexdigit()));
    // Kept on the next start.
    assert_eq!(Db::open(&path).unwrap().keyring_name().unwrap(), name);
    // And another database gets another.
    let other = dir.path().join("other.sqlite3");
    assert_ne!(Db::open(&other).unwrap().keyring_name().unwrap(), name);
}

#[test]
fn an_older_database_keeps_the_plain_keyring_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite3");
    // A database as the version before the names left it.
    let conn = Connection::open(&path).unwrap();
    let before = MIGRATIONS
        .iter()
        .position(|sql| sql.contains("CREATE TABLE meta"))
        .unwrap();
    for (i, sql) in MIGRATIONS[..before].iter().enumerate() {
        conn.execute_batch(&format!(
            "BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;",
            i + 1
        ))
        .unwrap();
    }
    drop(conn);
    assert_eq!(Db::open(&path).unwrap().keyring_name().unwrap(), "");
}

#[test]
fn stored_previews_are_made_again_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite3");
    let db = Db::open(&path).unwrap();
    db.conn
        .execute_batch(
            "INSERT INTO accounts (id, config, color) VALUES (1, '{}', 0);
             INSERT INTO folders (id, account_id, path, name) VALUES (1, 1, 'INBOX', 'INBOX');
             INSERT INTO messages (id, folder_id, uid, subject, from_addr, to_addr, cc_addr,
                                   date, unread, flagged, preview)
             VALUES (1, 1, 1, '', '{}', '[]', '[]', 0, 0, 0, 'Logo<https://x.org>'),
                    (2, 1, 2, '', '{}', '[]', '[]', 0, 0, 0, 'no text kept');
             INSERT INTO message_text (rowid, body)
             VALUES (1, 'Logo<https://x.org>' || char(10) || 'Hello Ada.');
             DELETE FROM meta WHERE key = 'previews';",
        )
        .unwrap();
    let previews = |db: &Db| -> Vec<String> {
        db.conn
            .prepare("SELECT preview FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    drop(db);
    let db = Db::open(&path).unwrap();
    assert_eq!(previews(&db), ["Hello Ada.", "no text kept"]);
    // Not at every start.
    db.conn
        .execute("UPDATE messages SET preview = 'kept' WHERE id = 1", [])
        .unwrap();
    drop(db);
    assert_eq!(previews(&Db::open(&path).unwrap())[0], "kept");
}

#[test]
fn text_taken_from_a_style_sheet_is_taken_again_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite3");
    let db = Db::open(&path).unwrap();
    let raw = "Subject: hi\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/alternative; boundary=a\r\n\r\n\
--a\r\nContent-Type: text/plain\r\n\r\n<!-- @font-face {font-family:Wingdings;} -->Dear Ada\r\n\
--a\r\nContent-Type: text/html\r\n\r\n<style>p {margin:0}</style><p>Dear Ada, welcome.</p>\r\n\
--a--\r\n";
    db.conn
        .execute_batch(
            "INSERT INTO accounts (id, config, color) VALUES (1, '{}', 0);
             INSERT INTO folders (id, account_id, path, name) VALUES (1, 1, 'INBOX', 'INBOX');
             INSERT INTO messages (id, folder_id, uid, subject, from_addr, to_addr, cc_addr,
                                   date, unread, flagged, preview)
             VALUES (1, 1, 1, '', '{}', '[]', '[]', 0, 0, 0, '<!-- @font-face'),
                    (2, 1, 2, '', '{}', '[]', '[]', 0, 0, 0, 'Plain');
             INSERT INTO message_text (rowid, body)
             VALUES (1, char(13, 10) || '<!-- @font-face {font-family:Wingdings;} -->Dear Ada'),
                    (2, 'Plain');
             DELETE FROM meta WHERE key = 'markup-text';",
        )
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO bodies (message_id, raw) VALUES (1, ?1)",
            [raw.as_bytes()],
        )
        .unwrap();
    drop(db);
    let db = Db::open(&path).unwrap();
    let preview = |db: &Db, id: i64| -> String {
        db.conn
            .query_row("SELECT preview FROM messages WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!(preview(&db, 1), "Dear Ada, welcome.");
    assert_eq!(preview(&db, 2), "Plain");
    let found: i64 = db
        .conn
        .query_row(
            "SELECT count(*) FROM message_text WHERE message_text MATCH 'welcome'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(found, 1, "search finds the letter's text");
    // Not at every start.
    db.conn
        .execute("UPDATE messages SET preview = 'kept' WHERE id = 1", [])
        .unwrap();
    drop(db);
    assert_eq!(preview(&Db::open(&path).unwrap(), 1), "kept");
}

#[test]
fn folder_offline_choice_is_kept() {
    let (db, _, inbox) = setup();
    assert_eq!(db.folder(inbox).unwrap().offline, Offline::default());
    let choice = Offline {
        keep: Keep::Days(30),
        bodies: true,
    };
    db.set_folder_offline(inbox, choice).unwrap();
    assert_eq!(db.folder(inbox).unwrap().offline, choice);
    assert_eq!(Keep::from_sql(Keep::All.to_sql().as_deref()), Keep::All);
    assert_eq!(Keep::from_sql(None), Keep::Newest);
}

#[test]
fn old_full_history_keeps_all_but_junk_and_trash() {
    let (mut db, account, inbox) = setup();
    db.replace_folders(
        account.id,
        &[
            ("INBOX".into(), "INBOX".into(), Some(FolderRole::Inbox)),
            ("Trash".into(), "Trash".into(), Some(FolderRole::Trash)),
        ],
    )
    .unwrap();
    db.keep_all_folders().unwrap();
    assert_eq!(db.folder(inbox).unwrap().offline.keep, Keep::All);
    let trash = db
        .folder_by_role(account.id, FolderRole::Trash)
        .unwrap()
        .unwrap();
    assert_eq!(trash.offline.keep, Keep::Newest);
}

#[test]
fn changes_made_offline_wait_in_order() {
    let (db, account, inbox) = setup();
    db.set_uid_validity(inbox, 7).unwrap();
    let flag = PendingChange::Flag {
        flag: PendingFlag::Seen,
        on: true,
    };
    db.queue_change(inbox, &[1, 2], &flag).unwrap();
    db.queue_change(inbox, &[3], &PendingChange::Delete)
        .unwrap();
    assert_eq!(db.pending_count().unwrap(), 2);
    // Only the delete takes messages out of the folder.
    assert_eq!(
        db.pending_removals(inbox).unwrap(),
        std::collections::HashSet::from([3])
    );
    let pending = db.pending_changes(account.id).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].2, Some(7));
    assert_eq!(pending[0].3, vec![1, 2]);
    assert_eq!(pending[0].4, flag);
    db.done_change(pending[0].0).unwrap();
    assert_eq!(db.pending_count().unwrap(), 1);
}

#[test]
fn uid_validity_change_drops_cache() {
    let (mut db, _, inbox) = setup();
    db.set_uid_validity(inbox, 1).unwrap();
    db.insert_messages(inbox, &[msg(1, 1, true)]).unwrap();
    db.set_uid_validity(inbox, 1).unwrap();
    assert_eq!(db.messages(inbox, 10).unwrap().len(), 1);
    db.set_uid_validity(inbox, 2).unwrap();
    assert!(db.messages(inbox, 10).unwrap().is_empty());
}

#[test]
fn a_renamed_folder_keeps_what_is_in_it() {
    let (mut db, account, inbox) = setup();
    let account = account.id;
    let listed = |paths: &[&str]| -> Vec<(String, String, Option<FolderRole>)> {
        let mut all = vec![("INBOX".into(), "INBOX".into(), Some(FolderRole::Inbox))];
        all.extend(
            paths
                .iter()
                .map(|p| (p.to_string(), p.rsplit('/').next().unwrap().into(), None)),
        );
        all
    };
    db.replace_folders(account, &listed(&["Work", "Work/2026", "Workshop"]))
        .unwrap();
    let id = |db: &Db, path: &str| {
        let folders = db.folders(account).unwrap();
        folders.iter().find(|f| f.path == path).map(|f| f.id)
    };
    let (work, inside) = (id(&db, "Work").unwrap(), id(&db, "Work/2026").unwrap());
    db.insert_messages(inside, &[msg(1, 1, true)]).unwrap();
    let mut labelled = msg(2, 1, true);
    labelled.labels = vec!["Work/2026".into(), "Workshop".into()];
    db.insert_messages(inbox, &[labelled]).unwrap();

    db.rename_folder(account, "Work", "B&APw-ro", Some("/"))
        .unwrap();
    // What the server lists afterwards changes nothing more.
    db.replace_folders(
        account,
        &[
            &listed(&["B&APw-ro/2026", "Workshop"])[..],
            &[("B&APw-ro".into(), "Büro".into(), None)],
        ]
        .concat(),
    )
    .unwrap();
    assert_eq!(id(&db, "B&APw-ro"), Some(work));
    assert_eq!(db.folder(work).unwrap().name, "Büro");
    assert_eq!(id(&db, "B&APw-ro/2026"), Some(inside));
    assert_eq!(db.messages(inside, 10).unwrap().len(), 1);
    assert!(id(&db, "Workshop").is_some());
    let labels = &db.messages(inbox, 10).unwrap()[0].labels;
    assert_eq!(*labels, ["Büro/2026", "Workshop"]);
}

#[test]
fn retain_and_flags() {
    let (mut db, _, inbox) = setup();
    db.insert_messages(inbox, &[msg(1, 1, true), msg(2, 2, true)])
        .unwrap();
    db.update_flags(
        inbox,
        &[(
            1,
            Flags {
                unread: false,
                flagged: true,
                answered: true,
                labels: Some(vec!["Work".into()]),
            },
        )],
    )
    .unwrap();
    let removed = db.retain_uids(inbox, &[1].into_iter().collect()).unwrap();
    assert_eq!(removed, 1);
    let left = db.messages(inbox, 10).unwrap();
    assert_eq!(left.len(), 1);
    assert!(!left[0].unread && left[0].flagged);
    assert!(left[0].answered);
    assert_eq!(left[0].labels, ["Work"]);
}

#[test]
fn replied_and_attachment_markers() {
    let (mut db, account, inbox) = setup();
    let mut with_files = msg(1, 1, true);
    with_files.has_attachments = true;
    db.insert_messages(inbox, &[with_files, msg(2, 2, true)])
        .unwrap();
    let ids = db.ids_by_message_id(account.id, "<2@test>").unwrap();
    assert_eq!(ids.len(), 1);
    db.set_answered(ids[0], true).unwrap();
    let list = db.messages(inbox, 10).unwrap();
    let by_uid = |uid| list.iter().find(|m| m.uid == uid).unwrap();
    assert!(by_uid(1).has_attachments && !by_uid(1).answered);
    assert!(by_uid(2).answered && !by_uid(2).has_attachments);
    // A downloaded body without attachments corrects the guess.
    db.set_has_attachments(by_uid(1).id, false).unwrap();
    assert!(
        !db.messages(inbox, 10)
            .unwrap()
            .iter()
            .any(|m| m.has_attachments)
    );
}

#[test]
fn bodies_and_preview() {
    let (mut db, _, inbox) = setup();
    db.insert_messages(inbox, &[msg(1, 1, true)]).unwrap();
    let (id, uid) = db.missing_bodies(inbox, 10).unwrap()[0];
    assert_eq!(uid, 1);
    db.store_body(id, b"raw", "Hello", "Hello world").unwrap();
    assert!(db.missing_bodies(inbox, 10).unwrap().is_empty());
    assert_eq!(db.raw_body(id).unwrap().as_deref(), Some(&b"raw"[..]));
    assert_eq!(db.message(id).unwrap().preview, "Hello");
}

#[test]
fn conversations_group_across_folders() {
    let (mut db, account, inbox) = setup();
    let sent = db
        .folder_by_role(account.id, FolderRole::Sent)
        .unwrap()
        .unwrap()
        .id;
    let in_thread = |uid, hours, key: &str, unread| NewMessage {
        thread_key: Some(key.into()),
        ..msg(uid, hours, unread)
    };
    db.insert_messages(
        inbox,
        &[
            in_thread(1, 5, "t1", false),
            in_thread(3, 1, "t1", true),
            msg(4, 2, false),
        ],
    )
    .unwrap();
    db.insert_messages(sent, &[in_thread(2, 3, "t1", false)])
        .unwrap();

    let threads = db.threads(inbox, 10).unwrap();
    assert_eq!(threads.len(), 2, "two conversations in the inbox");
    assert_eq!(threads[0].uid, 3, "newest message heads the conversation");
    assert_eq!(threads[0].thread_count, 3, "sent reply counts");
    assert!(threads[0].unread);
    assert_eq!(threads[1].thread_count, 1);

    let convo = db.conversation(threads[0].id).unwrap();
    let uids: Vec<u32> = convo.iter().map(|m| m.uid).collect();
    assert_eq!(uids, [1, 2, 3], "oldest first, sent reply included");
    assert_eq!(db.unified_threads(10).unwrap().len(), 2);
}

#[test]
fn threads_join_by_references_in_any_order() {
    let (mut db, account, inbox) = setup();
    let sent = db
        .folder_by_role(account.id, FolderRole::Sent)
        .unwrap()
        .unwrap()
        .id;
    let m = |uid, id: &str, refs: &[&str]| NewMessage {
        message_id: Some(id.into()),
        // What parse::headers would guess: first reference, else self.
        thread_key: Some(refs.first().copied().unwrap_or(id).into()),
        references: refs.iter().map(|r| r.to_string()).collect(),
        // One conversation's messages share their subject.
        subject: "Plans".into(),
        ..msg(uid, 10 - uid as i64, false)
    };
    // A reply that only has In-Reply-To (parent "b"), arriving before
    // anything else: its guessed key is "b".
    db.insert_messages(inbox, &[m(3, "c", &["b"])]).unwrap();
    // The original, with no references, is unrelated so far.
    db.insert_messages(inbox, &[m(1, "a", &[])]).unwrap();
    assert_eq!(db.threads(inbox, 10).unwrap().len(), 2);
    // The middle message references "a" and is "b": it bridges both.
    db.insert_messages(sent, &[m(2, "b", &["a"])]).unwrap();
    let threads = db.threads(inbox, 10).unwrap();
    assert_eq!(threads.len(), 1, "merged into one conversation");
    assert_eq!(threads[0].thread_count, 3);
    let ids: Vec<_> = db
        .conversation(threads[0].id)
        .unwrap()
        .into_iter()
        .map(|x| x.uid)
        .collect();
    assert_eq!(ids, [1, 2, 3]);
}

#[test]
fn search_matches_all_words_and_fields() {
    let (mut db, account, inbox) = setup();
    let sent = db
        .folder_by_role(account.id, FolderRole::Sent)
        .unwrap()
        .unwrap()
        .id;
    let with = |uid, subject: &str| NewMessage {
        subject: subject.into(),
        ..msg(uid, uid as i64, false)
    };
    db.insert_messages(
        inbox,
        &[
            with(1, "Quarterly report"),
            with(2, "Lunch plans"),
            with(3, "100% off_sale"),
        ],
    )
    .unwrap();
    // The same message in another folder appears once.
    db.insert_messages(sent, &[with(1, "Quarterly report")])
        .unwrap();

    let subjects = |q: &str| -> Vec<String> {
        db.search(q, 10)
            .unwrap()
            .into_iter()
            .map(|m| m.subject)
            .collect()
    };
    assert_eq!(subjects("quarterly"), ["Quarterly report"]);
    assert_eq!(
        subjects("report ada"),
        ["Quarterly report"],
        "sender matches too"
    );
    assert!(subjects("report nobody").is_empty(), "all words must match");
    assert_eq!(subjects("from:ada").len(), 3);
    assert_eq!(subjects("subject:lunch"), ["Lunch plans"]);
    assert_eq!(subjects("100%"), ["100% off_sale"]);
    assert!(subjects("off%sale").is_empty(), "wildcards are literal");
    assert!(subjects("   ").is_empty());
}

#[test]
fn directory_photos_stand_in_when_the_card_has_none() {
    let mut db = Db::in_memory().unwrap();
    let account = db
        .insert_account(&crate::config::guess_config("Me", "me@example.org"))
        .unwrap();
    let keep: std::collections::HashSet<String> =
        ["ada@example.org".to_owned(), "bob@example.org".to_owned()].into();
    db.apply_directory_photos(
        account.id,
        &[
            (
                "ada@example.org".into(),
                "https://p/ada".into(),
                b"ADA".to_vec(),
            ),
            (
                "bob@example.org".into(),
                "https://p/bob".into(),
                b"BOB".to_vec(),
            ),
        ],
        &keep,
    )
    .unwrap();
    assert_eq!(
        db.contact_photo("Ada@Example.org").unwrap().as_deref(),
        Some(&b"ADA"[..])
    );
    assert_eq!(db.directory_photo_urls(account.id).unwrap().len(), 2);
    // Bob left the organization.
    let keep: std::collections::HashSet<String> = ["ada@example.org".to_owned()].into();
    db.apply_directory_photos(account.id, &[], &keep).unwrap();
    assert_eq!(db.contact_photo("bob@example.org").unwrap(), None);
    assert!(db.contact_photo("ada@example.org").unwrap().is_some());
}

#[test]
fn address_book_cards_are_listed_by_name_with_all_their_addresses() {
    use crate::carddav::{Card, Changes};
    let mut db = Db::in_memory().unwrap();
    let account = db
        .insert_account(&crate::config::guess_config("Me", "me@example.org"))
        .unwrap();
    let card = |href: &str, name: Option<&str>, emails: &[&str], photo: bool| Card {
        href: href.into(),
        etag: None,
        name: name.map(Into::into),
        emails: emails.iter().map(|e| (*e).to_owned()).collect(),
        photo: photo.then(|| b"JPEG".to_vec()),
    };
    db.apply_book_changes(
        account.id,
        "/book/",
        &Changes {
            cards: vec![
                card("/book/1.vcf", Some("zoe"), &["zoe@x.org"], false),
                card(
                    "/book/2.vcf",
                    Some("Ada Lovelace"),
                    &["ada@x.org", "ada@home.net"],
                    true,
                ),
                card("/book/3.vcf", None, &["bob@y.org"], false),
            ],
            full: true,
            ..Default::default()
        },
    )
    .unwrap();
    let cards = db.book_contacts().unwrap();
    let names: Vec<&str> = cards.iter().map(|c| c.display()).collect();
    assert_eq!(names, ["Ada Lovelace", "bob@y.org", "zoe"]);
    assert_eq!(cards[0].emails, ["ada@x.org", "ada@home.net"]);
    assert!(cards[0].photo && !cards[1].photo);
    assert_eq!(cards[0].account, account.id);
}

#[test]
fn address_book_contacts_come_first_and_follow_changes() {
    use crate::carddav::{Card, Changes};
    let mut db = Db::in_memory().unwrap();
    let account = db
        .insert_account(&crate::config::guess_config("Me", "me@example.org"))
        .unwrap();
    let card = |href: &str, name: &str, emails: &[&str]| Card {
        href: href.into(),
        etag: Some("\"1\"".into()),
        name: Some(name.into()),
        emails: emails.iter().map(|e| (*e).to_owned()).collect(),
        photo: Some(b"JPEG".to_vec()),
    };
    // Seen in mail under another name.
    note_contacts(
        &db.conn,
        &Address {
            name: Some("A. L.".into()),
            email: "ada@x.org".into(),
        },
        &[],
        &[],
        10,
        false,
    )
    .unwrap();
    note_contacts(
        &db.conn,
        &Address {
            name: Some("Adam".into()),
            email: "adam@y.org".into(),
        },
        &[],
        &[],
        20,
        false,
    )
    .unwrap();
    let book = "/dav/card/me/default/";
    db.apply_book_changes(
        account.id,
        book,
        &Changes {
            cards: vec![card(
                "/dav/card/me/default/1.vcf",
                "Ada Lovelace",
                &["ada@x.org", "ada@home.net"],
            )],
            token: Some("t1".into()),
            full: true,
            ..Default::default()
        },
    )
    .unwrap();
    let found = db.contacts("ada", 10).unwrap();
    assert_eq!(found[0].name.as_deref(), Some("Ada Lovelace"), "{found:?}");
    assert_eq!(
        db.contact_photo("ADA@x.org").unwrap().as_deref(),
        Some(&b"JPEG"[..])
    );
    assert_eq!(db.contact_photo("adam@y.org").unwrap(), None);
    assert_eq!(found.len(), 3, "one row per address: {found:?}");
    assert_eq!(
        db.book_token(account.id, book).unwrap().as_deref(),
        Some("t1")
    );
    assert_eq!(
        db.card_etag(account.id, "/dav/card/me/default/1.vcf")
            .unwrap()
            .as_deref(),
        Some("\"1\"")
    );

    // Removed on the server: only the address from mail is left.
    db.apply_book_changes(
        account.id,
        book,
        &Changes {
            removed: vec!["/dav/card/me/default/1.vcf".into()],
            token: Some("t2".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let found = db.contacts("ada", 10).unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|a| a.email != "ada@home.net"));
    assert_eq!(db.contact_photo("ADA@x.org").unwrap(), None);

    // A book gone from the server takes its cards along.
    db.apply_book_changes(
        account.id,
        book,
        &Changes {
            cards: vec![card(
                "/dav/card/me/default/2.vcf",
                "Grace",
                &["grace@x.org"],
            )],
            ..Default::default()
        },
    )
    .unwrap();
    db.retain_books(account.id, &[]).unwrap();
    assert!(db.contacts("grace", 10).unwrap().is_empty());
}

#[test]
fn contacts_rank_people_you_write_to() {
    let (mut db, account, inbox) = setup();
    let sent = db
        .folder_by_role(account.id, FolderRole::Sent)
        .unwrap()
        .unwrap()
        .id;
    let person = |name: &str, email: &str| Address {
        name: Some(name.into()),
        email: email.into(),
    };
    let received = |uid, from: Address| NewMessage {
        from,
        ..msg(uid, 1, false)
    };
    db.insert_messages(
        inbox,
        &[
            received(1, person("Adam Smith", "adam@x.org")),
            received(2, person("Ada Lovelace", "ada@x.org")),
            received(3, person("Alerts", "noreply@x.org")),
        ],
    )
    .unwrap();
    db.insert_messages(
        sent,
        &[NewMessage {
            to: vec![person("Ada Lovelace", "ada@x.org")],
            ..msg(4, 1, false)
        }],
    )
    .unwrap();

    let emails = |q: &str| -> Vec<String> {
        db.contacts(q, 5)
            .unwrap()
            .into_iter()
            .map(|a| a.email)
            .collect()
    };
    assert_eq!(
        emails("ad"),
        ["ada@x.org", "adam@x.org"],
        "people you write to first"
    );
    assert_eq!(emails("lovel"), ["ada@x.org"], "matches names too");
    assert!(
        emails("noreply").is_empty(),
        "automated senders never suggested"
    );
    assert!(emails("a").is_empty(), "needs two characters");
}

#[test]
fn search_finds_words_in_message_text() {
    let (mut db, _, inbox) = setup();
    db.insert_messages(inbox, &[msg(1, 1, false), msg(2, 2, false)])
        .unwrap();
    let ids: Vec<_> = db
        .messages(inbox, 10)
        .unwrap()
        .into_iter()
        .map(|m| (m.uid, m.id))
        .collect();
    let id_of = |uid| ids.iter().find(|(u, _)| *u == uid).unwrap().1;
    db.store_body(
        id_of(1),
        b"raw",
        "",
        "Debian12 tests are also passing from the cluster",
    )
    .unwrap();
    db.store_body(id_of(2), b"raw", "", "Lunch on Friday?")
        .unwrap();
    let uids = |q: &str| -> Vec<u32> {
        db.search(q, 10)
            .unwrap()
            .into_iter()
            .map(|m| m.uid)
            .collect()
    };
    assert_eq!(uids("cluster"), [1]);
    assert_eq!(uids("deb"), [1], "word prefixes match");
    assert_eq!(uids("lunch friday"), [2]);
    assert!(
        uids("subject:cluster").is_empty(),
        "field searches skip the body"
    );
    assert!(
        uids("\"quoted").len() <= 2,
        "odd input does not break the query"
    );
    db.delete_messages(&[id_of(1)]).unwrap();
    let left: Vec<u32> = db
        .search("cluster", 10)
        .unwrap()
        .into_iter()
        .map(|m| m.uid)
        .collect();
    assert!(left.is_empty(), "index follows deletions");
}

#[test]
fn search_operators() {
    let (mut db, account, inbox) = setup();
    let projects = db
        .folders(account.id)
        .unwrap()
        .into_iter()
        .find(|f| f.name == "Projects")
        .unwrap()
        .id;
    let mut old = msg(1, 24 * 400, false);
    old.subject = "Quarterly report".into();
    old.has_attachments = true;
    let mut starred = msg(2, 2, true);
    starred.flagged = true;
    starred.from = Address {
        name: Some("Bob Builder".into()),
        email: "bob@example.org".into(),
    };
    starred.to = vec![Address {
        name: None,
        email: "team@example.org".into(),
    }];
    db.insert_messages(inbox, &[old, starred]).unwrap();
    db.insert_messages(projects, &[msg(3, 1, false)]).unwrap();
    let uids = |q: &str| -> Vec<u32> {
        let mut u: Vec<u32> = db
            .search(q, 10)
            .unwrap()
            .into_iter()
            .map(|m| m.uid)
            .collect();
        u.sort_unstable();
        u
    };
    assert_eq!(uids("from:bob"), [2]);
    assert_eq!(uids(r#"from:"Bob Builder""#), [2]);
    assert_eq!(uids("to:team"), [2]);
    assert_eq!(uids("subject:quarterly has:attachment"), [1]);
    assert_eq!(uids("is:unread"), [2]);
    assert_eq!(uids("is:read"), [1, 3]);
    assert_eq!(uids("is:read message"), [3]);
    assert_eq!(uids("is:starred"), [2]);
    assert_eq!(uids("in:projects"), [3]);
    assert_eq!(uids("in:inbox -quarterly"), [2]);
    let year_ago = (Utc::now() - chrono::Duration::days(365)).format("%Y-%m-%d");
    assert_eq!(uids(&format!("before:{year_ago}")), [1]);
    assert_eq!(uids(&format!("after:{year_ago}")), [2, 3]);
    assert!(uids("").is_empty());
}

#[test]
fn outbox_keeps_messages_until_sent() {
    let (db, account, _) = setup();
    let out = crate::models::Outgoing {
        to: vec![Address {
            name: None,
            email: "ada@example.org".into(),
        }],
        subject: "Later".into(),
        text: "Hello".into(),
        attachments: vec![crate::models::OutgoingAttachment {
            name: "a.bin".into(),
            mime_type: "application/octet-stream".into(),
            data: std::sync::Arc::new(vec![0, 1, 2, 255]),
        }],
        ..Default::default()
    };
    let at = Utc::now() + chrono::Duration::hours(1);
    let id = db.queue(account.id, &out, at).unwrap();
    let queued = db.outbox().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].message, out, "the message comes back whole");
    assert_eq!(queued[0].send_at.timestamp(), at.timestamp());
    db.queue_failed(id, "no network", at + chrono::Duration::minutes(1))
        .unwrap();
    let failed = &db.outbox().unwrap()[0];
    assert_eq!(
        (failed.attempts, failed.last_error.as_deref()),
        (1, Some("no network"))
    );
    db.queue_now(id).unwrap();
    let now = &db.outbox().unwrap()[0];
    assert!(now.send_at <= Utc::now() && now.next_try <= Utc::now());
    db.unqueue(id).unwrap();
    assert!(db.outbox().unwrap().is_empty());
}

#[test]
fn autocrypt_keeps_the_newest_key() {
    let db = Db::in_memory().unwrap();
    let at = |s: i64| DateTime::from_timestamp(s, 0).unwrap();
    let key = |k: &[u8]| crate::autocrypt::Announced {
        addr: "ada@example.org".into(),
        mutual: false,
        keydata: k.to_vec(),
    };
    assert_eq!(db.autocrypt_key("ada@example.org").unwrap(), None);
    db.remember_autocrypt(&key(b"new"), at(200)).unwrap();
    // An older message (synced later) does not bring back an old key.
    db.remember_autocrypt(&key(b"old"), at(100)).unwrap();
    assert_eq!(
        db.autocrypt_key("Ada@Example.org").unwrap().as_deref(),
        Some(&b"new"[..])
    );
    db.remember_autocrypt(&key(b"newer"), at(300)).unwrap();
    assert_eq!(
        db.autocrypt_key("ada@example.org").unwrap().as_deref(),
        Some(&b"newer"[..])
    );
}

#[test]
fn snoozed_conversations_hide_and_come_back_on_top() {
    let (mut db, _, inbox) = setup();
    db.insert_messages(inbox, &[msg(1, 1, false), msg(2, 48, false)])
        .unwrap();
    let id = |uid: u32| {
        db.messages(inbox, 10)
            .unwrap()
            .into_iter()
            .find(|m| m.subject == format!("Message {uid}"))
            .unwrap()
            .id
    };
    let (newer, older) = (id(1), id(2));
    let subjects = |db: &Db| -> Vec<String> {
        db.threads(inbox, 10)
            .unwrap()
            .into_iter()
            .map(|m| m.subject)
            .collect()
    };
    assert_eq!(subjects(&db), ["Message 1", "Message 2"]);

    // Snoozed: hidden, listed under Snoozed, nothing back yet.
    db.snooze(older, Utc::now() + chrono::Duration::hours(3))
        .unwrap();
    assert_eq!(subjects(&db), ["Message 1"]);
    assert_eq!(db.snoozed_count().unwrap(), 1);
    assert_eq!(db.snoozed(10).unwrap()[0].id, older);
    assert!(db.take_returned().unwrap().is_empty());

    // Back: on top (it "arrived" when it came back), announced once.
    db.snooze(older, Utc::now() - chrono::Duration::minutes(1))
        .unwrap();
    assert_eq!(subjects(&db), ["Message 2", "Message 1"]);
    assert_eq!(db.snoozed_count().unwrap(), 0);
    assert!(db.any_returned().unwrap());
    let back = db.take_returned().unwrap();
    assert_eq!(back.iter().map(|m| m.id).collect::<Vec<_>>(), [older]);
    assert!(db.take_returned().unwrap().is_empty());

    // Unsnoozed: back where its date puts it.
    db.unsnooze(older).unwrap();
    assert_eq!(subjects(&db), ["Message 1", "Message 2"]);
    let _ = newer;
}

#[test]
fn blocked_senders_by_address_or_domain() {
    let db = Db::in_memory().unwrap();
    db.block_sender("Spam@Shop.example").unwrap();
    db.block_sender("@ads.example").unwrap();
    db.block_sender("@ads.example").unwrap();
    let blocked = db.blocked_senders().unwrap();
    assert_eq!(blocked, ["@ads.example", "spam@shop.example"]);
    assert!(crate::models::is_blocked(&blocked, "SPAM@shop.example"));
    assert!(crate::models::is_blocked(&blocked, "x@ads.example"));
    assert!(!crate::models::is_blocked(
        &blocked,
        "x@sub.ads.example.org"
    ));
    assert!(!crate::models::is_blocked(&blocked, "friend@shop.example"));
    db.unblock_sender("@ADS.example").unwrap();
    assert_eq!(db.blocked_senders().unwrap(), ["spam@shop.example"]);
}

#[test]
fn deleting_account_cascades() {
    let (mut db, account, inbox) = setup();
    db.insert_messages(inbox, &[msg(1, 1, true)]).unwrap();
    db.delete_account(account.id).unwrap();
    assert!(db.accounts().unwrap().is_empty());
    assert!(db.unified_inbox(10).unwrap().is_empty());
}

#[test]
fn uids_are_found_by_message_id_however_it_is_written() {
    let (mut db, _, inbox) = setup();
    let mut copy = msg(7, 1, false);
    copy.message_id = Some("<1@test>".into());
    db.insert_messages(inbox, &[msg(1, 3, true), msg(2, 2, true), copy])
        .unwrap();
    // With or without angle brackets and spaces, as servers and headers differ.
    let mut found = db.uids_with_message_id(inbox, " <1@test> ").unwrap();
    found.sort_unstable();
    assert_eq!(found, [1, 7]);
    assert_eq!(db.uids_with_message_id(inbox, "2@test").unwrap(), [2]);
    assert!(
        db.uids_with_message_id(inbox, "<9@test>")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn replies_find_the_message_they_answer() {
    let (mut db, _account, inbox) = setup();
    let m = |uid, id: &str, refs: &[&str]| NewMessage {
        message_id: Some(id.into()),
        thread_key: Some("a".into()),
        references: refs.iter().map(|r| r.to_string()).collect(),
        // One conversation's messages share their subject.
        subject: "Plans".into(),
        ..msg(uid, 10 - uid as i64, false)
    };
    // a ← b ← c, and d answers a directly (its References list only a).
    db.insert_messages(
        inbox,
        &[
            m(1, "a", &[]),
            m(2, "b", &["a"]),
            m(3, "c", &["a", "b"]),
            m(4, "d", &["a"]),
        ],
    )
    .unwrap();
    let convo = db
        .conversation(db.threads(inbox, 10).unwrap()[0].id)
        .unwrap();
    let uid = |id: MessageId| convo.iter().find(|m| m.id == id).unwrap().uid;
    let mut pairs: Vec<(u32, u32)> = db
        .reply_parents(&convo)
        .unwrap()
        .into_iter()
        .map(|(child, parent)| (uid(child), uid(parent)))
        .collect();
    pairs.sort_unstable();
    assert_eq!(pairs, [(2, 1), (3, 2), (4, 1)]);
}

#[test]
fn a_reply_with_another_subject_starts_its_own_conversation() {
    let (mut db, _, inbox) = setup();
    let m = |uid, id: &str, refs: &[&str], subject: &str| NewMessage {
        message_id: Some(id.into()),
        thread_key: Some(refs.first().copied().unwrap_or(id).into()),
        references: refs.iter().map(|r| r.to_string()).collect(),
        subject: subject.into(),
        ..msg(uid, uid as i64, false)
    };
    // A build bot answering its last report with each new one; the
    // newest arrives first.
    db.insert_messages(inbox, &[m(3, "c", &["b"], "[ci] Build 3 failed")])
        .unwrap();
    db.insert_messages(inbox, &[m(2, "b", &["a"], "[ci] Build 2 failed")])
        .unwrap();
    db.insert_messages(inbox, &[m(1, "a", &[], "[ci] Build 1 failed")])
        .unwrap();
    assert_eq!(db.threads(inbox, 10).unwrap().len(), 3, "one each");
    // A real reply joins its report.
    db.insert_messages(inbox, &[m(4, "d", &["b"], "RE: [ci] build 2  failed")])
        .unwrap();
    let threads = db.threads(inbox, 10).unwrap();
    assert_eq!(threads.len(), 3);
    assert!(threads.iter().any(|t| t.thread_count == 2));

    // Mail filed before this rule is filed again once.
    db.conn
        .execute("UPDATE messages SET thread_key = 'a'", [])
        .unwrap();
    db.conn
        .execute("DELETE FROM meta WHERE key = 'conversations'", [])
        .unwrap();
    assert_eq!(db.threads(inbox, 10).unwrap().len(), 1);
    db.regroup_conversations().unwrap();
    let threads = db.threads(inbox, 10).unwrap();
    assert_eq!(threads.len(), 3);
    assert!(threads.iter().any(|t| t.thread_count == 2));
}

#[test]
fn rules_see_each_new_message_once() {
    use crate::models::{Rule, RuleField};
    let mut db = Db::in_memory().unwrap();
    let account = db
        .insert_account(&guess_config("Me", "me@example.org"))
        .unwrap()
        .id;
    let remote = [
        ("INBOX", "Inbox", Some(FolderRole::Inbox)),
        ("Receipts", "Receipts", None),
    ]
    .map(|(path, name, role)| (path.to_owned(), name.to_owned(), role));
    db.replace_folders(account, &remote).unwrap();
    let inbox = db
        .folder_by_role(account, FolderRole::Inbox)
        .unwrap()
        .unwrap()
        .id;
    let uids = |db: &Db| {
        let mut uids: Vec<u32> = db
            .take_unsorted(inbox)
            .unwrap()
            .iter()
            .map(|m| m.uid)
            .collect();
        uids.sort_unstable();
        uids
    };
    // What the first download brings is old mail.
    assert!(uids(&db).is_empty());
    db.set_uid_validity(inbox, 1).unwrap();
    db.insert_messages(inbox, &[msg(5, 1, true)]).unwrap();
    assert!(uids(&db).is_empty());
    db.insert_messages(inbox, &[msg(3, 9, true), msg(6, 0, true), msg(7, 0, true)])
        .unwrap();
    // 3 is older mail, downloaded later.
    assert_eq!(uids(&db), [6, 7]);
    assert!(uids(&db).is_empty());
    // Numbered anew: all old again.
    db.set_uid_validity(inbox, 2).unwrap();
    assert!(uids(&db).is_empty());

    db.mark_sorted(account, "6@test").unwrap();
    assert!(db.is_sorted(account, "6@test").unwrap());
    assert!(!db.is_sorted(account, "7@test").unwrap());

    let receipts = db
        .folders(account)
        .unwrap()
        .into_iter()
        .find(|f| f.role.is_none())
        .unwrap()
        .id;
    let mut rule = Rule {
        account_id: account,
        field: RuleField::Subject,
        text: " shop ".into(),
        moves: true,
        folder: Some(receipts),
        ..Default::default()
    };
    db.save_rule(&rule).unwrap();
    let saved = db.rules().unwrap().remove(0);
    rule.id = saved.id;
    rule.text = "shop".into();
    assert_eq!(saved, rule);
    rule.star = true;
    db.save_rule(&rule).unwrap();
    assert_eq!(db.rules().unwrap(), [rule.clone()]);
    assert!(rule.works());
    // Without its folder it waits, and does nothing: also not the star.
    db.replace_folders(account, &remote[..1]).unwrap();
    let left = db.rules().unwrap().remove(0);
    assert!(left.moves && left.folder.is_none() && !left.works());
    db.delete_rule(left.id).unwrap();
    assert!(db.rules().unwrap().is_empty());
}

#[test]
fn a_rule_finds_its_text_in_any_case() {
    use crate::models::{Rule, RuleField};
    let m = crate::compose::tests::original();
    let fits = |field, text: &str| {
        Rule {
            field,
            text: text.into(),
            ..Default::default()
        }
        .matches(&m)
    };
    assert!(fits(RuleField::From, "ADA"));
    assert!(fits(RuleField::From, "@example.org"));
    assert!(!fits(RuleField::From, "bob"));
    assert!(fits(RuleField::To, "bob@"));
    assert!(fits(RuleField::Subject, " plan "));
    assert!(!fits(RuleField::Subject, " "));
}
