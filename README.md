<div align="center">
  <img src="resources/icons/hicolor/scalable/apps/io.github.satyakommula96.Postnova.svg" width="128" height="128" alt="Postnova icon: a ribbon P with an envelope fold" />
  <h1>Postnova</h1>
  <p><strong>Private, fast email for the COSMIC™ desktop.</strong></p>
  <p>
    Push mail · no JavaScript in your inbox · PGP / S/MIME · calendar invites · send later
  </p>
</div>

![Postnova: a conversation, the chat view, a newsletter, an invitation, search, the calendar and contacts](resources/demo.gif)

A lightweight email client for the [COSMIC™](https://system76.com/cosmic) desktop, built with
[libcosmic](https://github.com/pop-os/libcosmic) (iced) and Rust.

> Postnova is an independent project. It is not affiliated with, endorsed by, or official
> software of System76; COSMIC™ is a trademark of System76, used here only to name the desktop
> Postnova is made for ([trademark policy](https://github.com/pop-os/cosmic-epoch/blob/master/TRADEMARK.md)).

> **Status:** in active development and usable day to day: IMAP accounts (password, Google or
> Microsoft sign-in) with push, a native HTML renderer, conversations, search with operators,
> a composer with send later and an offline outbox, a calendar and contacts, notifications and a
> panel applet, and PGP / S/MIME signing and encryption through GnuPG. What is planned is on
> [the roadmap](https://github.com/users/satyakommula96/projects/1).

Mail is cached in `~/.local/share/postnova/`; passwords are kept in the desktop keyring.

Closing the window keeps Postnova checking for new mail (turn this off in Settings →
Background, or quit with Ctrl+Q). Launching it again reopens the window. Settings can also add
a login entry that starts it hidden (`cosmic-ext-postnova --background`). The inbox's unread count is
published for docks that read the Unity launcher API. COSMIC's dock doesn't read it yet
([pop-os/cosmic-applets#1563](https://github.com/pop-os/cosmic-applets/issues/1563)), so the
window title carries it, and the **Postnova panel applet** (`cosmic-ext-postnova-applet`, installed with
the package) shows it in the panel: add it in Settings → Desktop → Panel → Applets.

## Debugging

Logs go to the terminal and to `~/.local/state/postnova/postnova.log`
(the previous run is kept as `postnova.log.1`). Passwords and message contents are never logged.

```sh
POSTNOVA_DEBUG=1 cargo run        # detailed logs for Postnova
RUST_LOG=debug cargo run             # everything, including libraries
cargo run -- --test-notification     # check desktop notifications work
```

Test coverage: `just coverage` (needs `cargo install cargo-llvm-cov`) opens an HTML report; CI
shows a summary on each run and uploads `lcov.info` as the `coverage-lcov` artifact.

## Testing against a real server

```sh
docker run -d --rm --name cm-greenmail -p 3025:3025 -p 3143:3143 \
  -e GREENMAIL_OPTS='-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=me:secret@localhost' \
  greenmail/standalone:2.1.2
cargo test -p mail-core --test greenmail -- --ignored
```

The same tests run against [Stalwart](https://github.com/stalwartlabs/stalwart), which CI also
checks:

```sh
scripts/stalwart-test-server.sh
MAIL_TEST_DOMAIN=example.org MAIL_TEST_FULL_LOGIN=1 \
  cargo test -p mail-core --test greenmail -- --ignored
```

Add `MAIL_TEST_CARDDAV_URL=http://127.0.0.1:18080/.well-known/carddav` to test address
books (CardDAV) too, and `MAIL_TEST_CALDAV_URL=http://127.0.0.1:18080/.well-known/caldav` for
calendars (CalDAV).

Add `MAIL_TEST_SIEVE_PORT=34190` to test server-side filters (ManageSieve) too.

## Building

System packages (Debian/Ubuntu/Pop!_OS):

```sh
sudo apt install cargo just libxkbcommon-dev libwayland-dev libexpat1-dev libfontconfig-dev libfreetype-dev libdbus-1-dev pkg-config
```

```sh
just run          # build and run (release)
just check        # fmt + clippy + tests
sudo just install # install binary, desktop file, metainfo and icon
```

### Debian package

```sh
just deb                                        # target/debian/cosmic-ext-postnova_<version>_<arch>.deb
sudo apt install ./target/debian/cosmic-ext-postnova_*.deb
sudo apt remove cosmic-ext-postnova                     # uninstall; mail cache and settings stay in ~/.local/share and ~/.config
```

### RPM package

```sh
sudo apt install rpm                            # rpmbuild, on Debian/Ubuntu; "rpm-build" on Fedora
just rpm                                        # target/rpm/cosmic-ext-postnova-<version>-1.<arch>.rpm
sudo dnf install ./target/rpm/cosmic-ext-postnova-*.rpm
```

From the first release after 0.6.0, releases have the packages and the
AppImage for 64-bit Arm (`arm64`, `aarch64`) as well as x86-64.
[packaging/README.md](packaging/README.md) has more on how they are made.

### Flatpak

Each release also has a Flatpak, `postnova-<version>-x86_64.flatpak`. Its
runtime comes from Flathub:

```sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user ./postnova-*-x86_64.flatpak
flatpak run io.github.satyakommula96.Postnova
```

The Flatpak keeps its own mail cache and settings, apart from the Debian
package's; both can be installed side by side. The panel applet comes with
the Debian package and the AppImage.

### AppImage

Each release also has an AppImage, `Postnova-<version>-x86_64.AppImage`:
make it executable and run it. It carries the panel applet too: the
first time Postnova starts from the AppImage it adds the applet to
`~/.local/share/applications` (unless a package already installed it),
so it can be added in Settings → Desktop → Panel → Applets. Moving the
AppImage is fine; starting it again updates the applet's entry.

From the first release after 0.5.0, tools such as Gear Lever and
AppImageUpdate can update it, downloading only what changed.

Passwords are stored in the desktop keyring (Secret Service), so a keyring
such as gnome-keyring needs to be running.

### Checking a download

From the first release after 0.5.0, GitHub signs every file as built from
this repository by its release workflows. With the
[GitHub CLI](https://cli.github.com):

```sh
gh attestation verify Postnova-*-x86_64.AppImage -R satyakommula96/postnova
```

## Layout

| Path | What |
| --- | --- |
| `src/` | The COSMIC application: sidebar, message list, reader |
| `crates/mail-core/` | Accounts, sync, storage and sending (UI-independent) |
| `i18n/` | Fluent translations |
| `resources/` | Desktop entries and AppStream metadata (templates; `build.rs` adds translations into `target/xdgen/`), icons |

## Translators

[Fluent](https://projectfluent.org/) is used to translate Postnova. The
translation files are in the [`i18n`](i18n) directory, one folder per
language. To start a new translation, copy the English folder
(`i18n/en`) to a folder named after the language's ISO 639-1 code (for
example `i18n/ja`, or `i18n/pt-BR` for a regional variant), then
translate each message in `cosmic_ext_postnova.ftl`. A message that
needs no translation can be left out: it falls back to English.

Postnova is fully translated into German. Spanish, French, Hindi,
Italian, Dutch, Brazilian Portuguese and Swedish so far have only the
launcher and app store text; the rest of the app is shown in English
until it is translated.

## License

GPL-3.0-only. See [LICENSE](LICENSE).
