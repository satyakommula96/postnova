# Stalwart support: plan

[Stalwart](https://github.com/stalwartlabs/stalwart) is an open-source mail and collaboration
server written in Rust. One account on it speaks IMAP4rev2, POP3, SMTP, **JMAP** (mail, Sieve,
WebSocket push, blobs, quotas), **CalDAV / CardDAV / WebDAV** and ManageSieve. That makes it a
good reference server for everything Postnova still lacks: a modern mail protocol, contacts,
calendars and server-side filters.

This plan goes in stages. Each stage is useful and shippable on its own, and the early ones help
every user, not only Stalwart users.

## Where we stand

| Area | Today | With Stalwart |
| --- | --- | --- |
| Mail | IMAP + SMTP, IDLE push per folder | Works over IMAP/SMTP, tested in CI; JMAP would replace both |
| Server lookup | Presets, autoconfig XML, ISP DB, MX, SRV, probing | Stalwart publishes autoconfig and `/.well-known/jmap` |
| Sign-in | Password, or OAuth with a built-in client ID (Google, Microsoft) or custom endpoints | Password / app password; OAuth via Stalwart's own OpenID provider (to verify) |
| Contacts | Learned from mail (`contacts` table) for autocomplete | CardDAV address books |
| Calendar | Invitations only: show, Accept / Maybe / Decline (`calendar.rs`) | CalDAV calendars |
| Filters | Block sender (local rule, moves to Junk) | Sieve scripts on the server (JMAP Sieve, ManageSieve) |

## Stage 0: Stalwart works today over IMAP ✅

A Stalwart account can be added and used with no new protocol code, and CI checks it.

- `scripts/stalwart-test-server.sh` starts `stalwartlabs/stalwart:v1` in Docker and sets it
  up through Stalwart's own JMAP administration objects (`x:Domain`, `x:Account`,
  `x:NetworkListener`…): plain IMAP and submission listeners on the GreenMail test ports, the
  domain `example.org` and the tests' users. Being a test server, it allows logins without TLS,
  short passwords and unthrottled sending.
- The IMAP integration tests take the server from the environment
  (`MAIL_TEST_DOMAIN`, `MAIL_TEST_FULL_LOGIN`, `MAIL_TEST_HOST`, `MAIL_TEST_*_PORT`) and run
  against both GreenMail and Stalwart in CI.

What it found:

- **Drafts piled up on Stalwart.** Replacing a draft searched the Drafts folder with
  `SEARCH HEADER Message-ID`, which Stalwart answers with nothing (even
  `HEADER Message-ID ""`, which RFC 9051 says matches every message with the header). Every
  save left another copy. Postnova now falls back to fetching the folder's Message-ID headers
  and comparing them itself. Worth reporting to Stalwart.
- **"Download older mail" did nothing for quiet folders on CONDSTORE servers.** A folder whose
  STATUS had not changed took the quick path and skipped the full sync, which is where older
  mail was fetched. This hit every CONDSTORE server (Dovecot, Fastmail, Gmail…), not only
  Stalwart; GreenMail has no CONDSTORE, so the tests never took that path. Older mail is now
  fetched on the quick path too while the folder is incomplete.
- Stalwart logs in with the full address, names its folders "Sent Items", "Deleted Items" and
  "Junk Mail" with special-use flags (found by role correctly), and speaks IMAP4rev2.
- Out of the box Stalwart has no plain IMAP (143) or submission (587) listener, only implicit
  TLS on 993 and 465, and rate-limits sending (5 connections a second from one address, 25
  messages an hour to one recipient). Real accounts use 993/465 with TLS, which server lookup
  already prefers.
- JMAP: `/.well-known/jmap` redirects to `/jmap/session`. The session offers mail,
  submission, Sieve, contacts, calendars, quotas, blobs, WebSocket and push. Its `apiUrl` uses
  the server's configured hostname, so the JMAP client must follow the session's URLs, and the
  test server will need a hostname tests can reach.

## Stage 1: one interface for mail backends (large, no visible change)

Today `MailService` (`service.rs`, ~1,900 lines) calls `imap::` and `smtp::` directly, and the
database is keyed by IMAP ids (`UNIQUE (folder_id, uid)`, `uid_validity`, `uid_next`,
`modseq`). JMAP cannot fit in without a seam.

- A `Backend` trait per account, holding what the service needs:
  `list_folders`, `sync_folder` (since a saved state), `fetch_raw`/`fetch_many`, `set_flags`,
  `move`, `delete`, `append` (drafts, Sent), `create_folder`/`delete_folder`, `search`,
  `send`, and `push` (a stream of "something changed" events).
- `ImapBackend` wraps today's `imap.rs` + `smtp.rs` with the same behaviour (session pool,
  IDLE, CONDSTORE quick sync).
- Database (moved to stage 2): a provider-neutral `remote_id TEXT` on messages and folders, next to `uid`, and a
  per-folder `sync_state TEXT` (IMAP: uidvalidity/uidnext/modseq; JMAP: a state string).
  A migration fills them from existing rows, so nothing has to download again.
- `AccountConfig` gets a `protocol` field (`Imap` by default, so old accounts load unchanged).
- Done in steps, each its own PR:
  1. ✅ `backend::Connection` (IMAP only): the session pool, fetching messages, flags,
     moves, deletes, folder list/create/delete and saving to Sent go through it. Sync, IDLE
     and drafts still reach the IMAP session through `Connection::imap()`.
  2. ✅ Sync (folder state, quick and full sync, older mail, prefetch) behind `Connection`.
  3. ✅ Push (IDLE), drafts, server search and login checks; `Connection::imap()` goes away.
  4. ✅ `AccountConfig::protocol` (`Imap` by default). A JMAP account is refused at login
     for now. The database columns move to stage 2, where the JMAP sync that fills them is
     written and tested against Stalwart, so the schema follows real use.
- Exit: the IMAP and GreenMail/Stalwart tests pass unchanged; no user-visible difference.
  This is the riskiest stage, because it touches all of syncing. Land it in small PRs, one
  operation at a time.

## Stage 2: JMAP mail, reading (large)

RFC 8620 (core) and RFC 8621 (mail). Our own small client in `mail-core/src/jmap/`, on the
`reqwest` client we already have: only the methods we use, serde types, batched requests with
back-references.

- Discovery: `/.well-known/jmap` on the domain (and the `_jmap._tcp` SRV record), tried before
  IMAP lookup. If found, the form offers JMAP and keeps IMAP as a fallback.
- Session: account id, capabilities, `apiUrl`, `downloadUrl`, `eventSourceUrl`.
- Database: the `remote_id` and `sync_state` columns planned in stage 1, filled by the JMAP
  sync and migrated from existing IMAP rows.
- Sync: `Mailbox/get` + `Mailbox/changes`, `Email/query` + `Email/get` for headers, then
  `Email/changes` with the saved state; `cannotCalculateChanges` falls back to a full resync.
- Bodies: `Email/get` with `blobId`, raw message download (the HTML renderer and the
  PGP/S/MIME code already work on raw RFC 5322 bytes, so they need no changes).
- **Labels, not folders:** a JMAP email can be in several mailboxes (`mailboxIds`). This maps
  onto what we already show for Gmail: the message is stored once per mailbox it is in, and
  the extra mailboxes appear as label chips.
- Push: EventSource (`eventSourceUrl`) first, which is plain HTTP. One connection per account
  replaces one IMAP IDLE connection per folder. WebSocket push (RFC 8887) later if needed.
- Exit: a Stalwart account added over JMAP syncs, shows mail, and updates live.

## Stage 3: JMAP mail, acting and sending (medium)

- `Email/set`: keywords (`$seen`, `$flagged`, `$answered`), `mailboxIds` changes (move,
  archive, junk, trash), destroy.
- Drafts: `Email/import` of the raw draft into the Drafts mailbox.
- Sending: `Email/import` + `EmailSubmission/set` with `onSuccessUpdateEmail` (move to Sent,
  drop `$draft`). No SMTP connection; one login covers everything. The offline outbox and
  send later keep working, because they sit above the backend.
- Server search: `Email/query` with a filter built from our search operators (`from:`,
  `subject:`, `has:attachment`, `before:`…), which map almost one to one.
- Exit: every action in the app works on a JMAP account. The Stalwart test suite covers them.

## Stage 4: server-side filters with Sieve (medium)

- JMAP Sieve (RFC 9661) when the account is JMAP; ManageSieve (RFC 5804) for IMAP accounts on
  servers that offer it (Stalwart, Dovecot, Fastmail, mailbox.org…).
- First use: **Block sender** writes a Sieve rule, so blocked mail goes to Junk even when
  Postnova is closed or another device fetches it first. The local rule stays for servers
  without Sieve.
- Later: a small rules editor (from / subject / list contains X → move, label, mark read),
  saved as a Sieve script Postnova owns, without touching scripts the user wrote elsewhere.

## Stage 5: contacts over CardDAV (medium) ✅ first step

Done (`mail-core/src/dav.rs`, shared with CalDAV later, and `carddav.rs`):

- Discovery from `/.well-known/carddav` on the account's server (the JMAP server, or the
  incoming server's host over HTTPS), then the user's address-book home and its address books.
  `AccountConfig::carddav` overrides where to start. Redirects are followed without turning a
  PROPFIND into a GET.
- Sync: `sync-collection` (RFC 6578) with each book's saved token, `addressbook-multiget` for
  what changed; a token the server no longer takes lists the book again, and only cards whose
  etag changed are downloaded. Books gone from the server are forgotten.
- vCard 3/4: the name (FN, else N) and every email address. Photos come later.
- The cache keeps one row per address on a card (`address_book`); the composer's suggestions
  put address-book contacts first, with their address-book names, then the people learned
  from mail.
- Each account's books are synced in the background with its mail, at most every half hour.
- Tested against Stalwart in CI: a card added, changed and deleted by another app.

- The providers' own servers: Fastmail, iCloud, Yahoo and Mailbox.org accounts (found by
  their incoming server, so custom domains hosted there too) use the provider's CardDAV and
  CalDAV addresses with the mail login (an app password). Gmail is left out: Google's servers
  need OAuth permissions Postnova does not ask for.
- Photos on the cards (embedded ones only; links to pictures elsewhere are not followed) are
  shown in place of the sender's initials, before sender logos.

Next:

- Gmail's address book and calendar, if Postnova asks Google for those permissions.
- JMAP Contacts for JMAP accounts once the spec and Stalwart's support settle.

## Stage 6: calendars over CalDAV (large) ✅ first step

Also on the roadmap ("a full calendar").

Done (`mail-core/src/caldav.rs`, on the WebDAV layer of stage 5):

- Answering an invitation also puts the meeting into the user's calendar, found from
  `/.well-known/caldav` (`AccountConfig::caldav` overrides it): the invitation as received,
  without its METHOD, with the user's PARTSTAT. A copy already in a calendar (found by UID with
  a `calendar-query`) is updated in place; declining takes it out.
- The organizer is marked `SCHEDULE-AGENT=CLIENT` (RFC 6638), so a server that does scheduling
  itself does not send the organizer a second answer: Postnova already mailed one.
- The calendar is best effort: the answer counts as sent even when the calendar could not be
  changed, and the toast says when it was.
- Tested against Stalwart in CI: accepted, then declined.

- A cancellation (METHOD:CANCEL) offers "Remove from calendar". Only a cancellation from the
  meeting's own organizer (as the calendar has it) removes it, so a forged one cannot.
- A read-only agenda (Agenda in the sidebar, for accounts that may have calendars): the coming
  week, day by day, from every account. It asks the calendars each time it opens with a
  `calendar-query` time range and lets the server expand recurring events (RFC 4791 9.6.5),
  rather than keeping a copy in sync with `sync-collection` and expanding RRULEs here.
  Cancelled occurrences are left out.

Next:

- Keep the agenda's events on disk so it works offline, if that turns out to matter.
- A full editable calendar is a product of its own; decide then whether it belongs in a mail
  client or in a separate COSMIC app that shares the same account and code.

## Testing and CI

- A `stalwart` Docker service next to GreenMail in CI. A setup script creates the domain and
  users and prints their passwords for the tests.
- The same test bodies run against `ImapBackend` (GreenMail, Stalwart) and `JmapBackend`
  (Stalwart), so the two backends cannot drift apart.
- JMAP fixtures (recorded JSON) for unit tests of parsing and change handling, without a server.

## Order and size

| Stage | Size | Depends on | Helps |
| --- | --- | --- | --- |
| 0 Stalwart over IMAP ✅ | small | – | Stalwart users now; a second test server |
| 1 Backend interface | large | – | Everyone (cleaner sync code); unblocks 2–3 |
| 2 JMAP read | large | 1 | Stalwart, Fastmail, Cyrus users |
| 3 JMAP act + send | medium | 2 | Same |
| 4 Sieve | medium | – (JMAP Sieve needs 2) | Everyone on Sieve servers |
| 5 CardDAV | medium | – | Most providers |
| 6 CalDAV | large | – | Most providers |

Stages 4–6 do not depend on JMAP and can run in parallel with stages 1–3. Stage 0 should come
first: it is small, it gives us the test server everything else uses, and it tells us how
much of Stalwart already works.

## Open questions

- **OAuth:** Stalwart's documentation says mail applications can get a client id from its
  registration endpoint without any credentials, following the OAuth profile for open public
  clients (draft-ietf-mailmaint-oauth-public), and that its discovery document advertises it.
  So Postnova could offer OAuth sign-in to any Stalwart server with no client ID in the build.
  Not tried yet: the endpoint and the discovery document need checking against the test server.
- **JMAP for Calendars / Contacts:** use them instead of CalDAV/CardDAV on JMAP accounts once
  they are stable, or stay with DAV for every server? DAV covers far more providers.
- **POP3:** not planned; IMAP or JMAP is available wherever POP3 is.
- **Exchange (EWS / ActiveSync):** not planned; Microsoft accounts are reached over IMAP
  with OAuth.
