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

## Stage 2: JMAP mail, reading and changing (large) ✅ backend

RFC 8620 (core) and RFC 8621 (mail). Our own small client in `mail-core/src/jmap.rs`, on the
`reqwest` client we already have: only the methods we use, on `serde_json` values.

Done (`Connection::Jmap`; every integration test also runs over JMAP against Stalwart in CI):

- Session: `/.well-known/jmap` on the account's incoming server (host, port, TLS as for IMAP),
  with Basic auth for passwords and Bearer for OAuth tokens.
- Folders are mailboxes, named by their path of names ("Work/Clients"). A top-level "Archive"
  or "Junk" without a role counts as that folder; the app's own Archive/Junk get the role.
- Database: `messages.remote_id`, the server's email id. JMAP messages get UIDs made up
  locally (newest highest), so the rest of the cache and the app work the same for both
  protocols. The `sync_state` column was not needed.
- Sync: `Email/query` (newest first) + `Email/get` of the header fields the cache keeps,
  parsed by the same code as IMAP headers; ids gone from the server are dropped, keywords
  become flags. Older mail and server search (`Email/query` with a filter built from the
  search operators) work as over IMAP.
- Bodies: `blobId` + the session's download URL.
- Changes: keywords (`$seen`, `$flagged`, `$answered`), moves (`mailboxIds`), deletes,
  folders (`Mailbox/set`), drafts and Sent copies (upload + `Email/import`).
- Push: the EventSource stream; a new `Email` state wakes the inbox sync.
- Adding an account: besides the usual lookup (not for the presets), a JMAP server is looked
  for at the `_jmap._tcp` SRV record, then `/.well-known/jmap` on the incoming server and on
  the domain. One that answers with a login challenge or a session is used; "Server settings"
  has a Protocol choice to switch back to IMAP and SMTP, or to type a JMAP server by hand.
- Test server: `STALWART_PUBLIC_URL` makes Stalwart's session point at an address the tests
  reach.

Next:

- **Cheaper syncs:** `Email/changes` with the saved state instead of listing each folder's ids,
  and one sync for the account instead of one per folder.
- **Labels:** a JMAP email can be in several mailboxes (`mailboxIds`); show the extra ones as
  label chips, as for Gmail.

## Stage 3: JMAP sending (small) ✅

- Sending: upload, `Email/import` into Sent (marked read), then `EmailSubmission/set` with the
  identity for the From address (or for its domain) and the envelope's recipients, Bcc
  included, in one request. A submission the server refuses deletes the copy again. Without
  a Sent folder the copy goes to the inbox and is deleted once submitted. No SMTP connection;
  one login covers everything. The offline outbox and send later work as before: the outbox
  tests also run with the JMAP server unreachable.
- A JMAP account needs no SMTP settings.

## Stage 4: server-side filters with Sieve (medium) 🚧

Done for IMAP accounts (ManageSieve, RFC 5804, `mail-core/src/sieve.rs`):

- **Block sender** writes Postnova's own script, `postnova`, on the account's ManageSieve
  server (the incoming server's host on port 4190, STARTTLS; `AccountConfig::sieve` overrides
  it). The script files mail from blocked addresses and domains in Junk, with
  `:specialuse "\Junk"` where the server knows that extension. Unblocking rewrites it.
- It is made active only when no other script is: a script the user wrote elsewhere is
  never replaced.
- While Postnova's script is active, the server does the blocking, even with Postnova closed
  or another device fetching first, and the app's own rule leaves that account alone. The
  app's rule stays for servers without ManageSieve (Gmail, Outlook, Yahoo, iCloud, Fastmail…,
  which are not even asked) and for accounts with a script of the user's.
- Each run brings every account's script up to date once, at its first sync.
- Tested against Stalwart in CI: a fresh client without the app's rule finds blocked mail in
  Junk, and unblocked mail in the inbox again.

Next:

- JMAP accounts: the same script through JMAP Sieve (RFC 9661, `SieveScript/set`).
- Later: a small rules editor (from / subject / list contains X → move, label, mark read),
  saved in the same script.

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
  CalDAV addresses with the mail login (an app password). Google accounts signed in through
  the browser use Google's CardDAV and CalDAV servers with the same sign-in (see
  `docs/oauth.md`); Gmail with an app password keeps mail only.
- Photos on the cards (embedded ones only; links to pictures elsewhere are not followed) are
  shown in place of the sender's initials, before sender logos.

Next:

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
- The same test bodies run over IMAP (GreenMail, Stalwart) and JMAP (Stalwart), so the two
  backends cannot drift apart. ✅
- JMAP fixtures (recorded JSON) for unit tests of parsing and change handling, without a server.

## Order and size

| Stage | Size | Depends on | Helps |
| --- | --- | --- | --- |
| 0 Stalwart over IMAP ✅ | small | – | Stalwart users now; a second test server |
| 1 Backend interface | large | – | Everyone (cleaner sync code); unblocks 2–3 |
| 2 JMAP read + act | large | 1 | Stalwart, Fastmail, Cyrus users |
| 3 JMAP send | small | 2 | Same |
| 4 Sieve | medium | – (JMAP Sieve needs 2) | Everyone on Sieve servers |
| 5 CardDAV | medium | – | Most providers |
| 6 CalDAV | large | – | Most providers |

Stages 4–6 do not depend on JMAP and can run in parallel with stages 1–3. Stage 0 should come
first: it is small, it gives us the test server everything else uses, and it tells us how
much of Stalwart already works.

## Open questions

- **OAuth:** ✅ answered. Stalwart publishes its OAuth server's metadata (RFC 8414) with an open
  registration endpoint (RFC 7591), PKCE and a mail scope. When adding an account, Postnova
  looks for such a server on the JMAP server (or `https://<incoming host>`), signs in on the
  server's own page by default, and registers itself at the first sign-in; the client ID it
  gets is kept for refreshing. Tested end to end against Stalwart over JMAP (OAuth over IMAP
  needs TLS, which the test server lacks).
- **JMAP for Calendars / Contacts:** use them instead of CalDAV/CardDAV on JMAP accounts once
  they are stable, or stay with DAV for every server? DAV covers far more providers.
- **POP3:** not planned; IMAP or JMAP is available wherever POP3 is.
- **Exchange (EWS / ActiveSync):** not planned; Microsoft accounts are reached over IMAP
  with OAuth.
