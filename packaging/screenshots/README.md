# Screenshots

The store screenshots in `resources/screenshots/` come from a demo mailbox
on a local GreenMail server and a demo calendar and address book on a local
Stalwart (fictional people and companies), never from real mail. To make
them again:

```sh
docker run -d --rm --name pn-demo-greenmail -p 3025:3025 -p 3143:3143 \
  -e GREENMAIL_OPTS='-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=alex:demo@example.com -Dgreenmail.users.login=email' \
  greenmail/standalone:2.1.2
python3 packaging/screenshots/seed_demo.py
NAME=pn-demo-stalwart IMAP_PORT=3144 SMTP_PORT=3026 HTTP_PORT=18081 SIEVE_PORT=34191 \
  USERS=alex PASSWORD=demo DOMAIN=example.com scripts/stalwart-test-server.sh
python3 packaging/screenshots/seed_dav.py

# A separate profile, with its own keyring entry (required: passwords are
# keyed by account number, so the demo would replace your real account's).
D=$(mktemp -d)
export XDG_DATA_HOME=$D/data XDG_CONFIG_HOME=$D/config XDG_CACHE_HOME=$D/cache \
       XDG_STATE_HOME=$D/state POSTNOVA_KEYRING_SERVICE=io.github.satyakommula96.Postnova.Demo
cargo run -p mail-core --example demo_account
POSTNOVA_SCREENSHOTS=$PWD/resources/screenshots cargo run
```

The app opens each view in turn (`src/screenshots.rs`), saves the window
as a PNG and quits. It runs beside a Postnova that is already open.

## The README's GIF

`packaging/screenshots/record-tour.sh` starts the same demo, opens Postnova
on it beside your own, and records the window while you click through it
(GPU Screen Recorder, `com.dec05eba.gpu_screen_recorder`). Press Enter to
start and to stop; it then makes `resources/demo.gif` from the recording
(`TRIM_START`, `TRIM_END`, `WIDTH` and `FPS` adjust it) and removes the
demo account and its password.
