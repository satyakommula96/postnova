// SPDX-License-Identifier: GPL-3.0-only

//! Writing a message: new, reply, reply all or forward. Plain text for now;
//! the rich-text editor comes later.

use std::sync::Arc;

use cosmic::iced::widget::text_editor;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::compose::{self, Draft};
use mail_core::models::{Account, AccountId, Outgoing};

use super::spell_editor::{Body, Misspelled, spell_editor};
use crate::fl;
use crate::spelling::Checker;

#[derive(Debug, Clone)]
pub enum Msg {
    Account(usize),
    To(String),
    Cc(String),
    Bcc(String),
    ShowCc,
    Subject(String),
    Edit(text_editor::Action),
    /// A right click on a misspelled word, or (`None`) elsewhere.
    Misspelled(Option<Misspelled>),
    /// What a misspelled word may have been.
    Corrections(String, Vec<String>),
    /// Take the n-th of them.
    Correct(usize),
    /// Take the word as right: from now on, or (`false`) for now.
    LearnWord(bool),
    CloseCorrections,
    Send,
    Discard,
    SaveDraft,
    Format(Format),
    /// Paragraph style: 0 normal, 1-3 heading levels.
    Paragraph(usize),
    TogglePreview,
    ToggleEmoji,
    Emoji(&'static str),
    /// Links in the preview do nothing.
    Ignore,
    /// Open the file picker (handled by the app).
    Attach,
    /// Files dragged onto the composer, as a `text/uri-list`.
    FilesDropped(Vec<u8>),
    /// Take the n-th address suggestion.
    Suggestion(usize),
    /// Enter in an address field takes the top suggestion.
    SubmitAddress,
    /// The × on a recipient chip: field and position.
    RemoveAddress(AddressField, usize),
    /// A recipient chip was clicked: copy its address (handled by the app).
    CopyAddress(String),
    /// Something was dropped on an address field: its type and data, a
    /// recipient chip ([`RECIPIENT_MIME`]) or addresses as text.
    AddressDropped(AddressField, String, Vec<u8>),
    /// Something that can be dropped is over this address field, or over
    /// none of them.
    DropHover(Option<AddressField>),
    /// An address input gained or lost focus.
    AddressFocus(AddressField, bool),
    /// Show or hide the "Send later" choices.
    ToggleSendLater,
    /// The typed date and time for "Send later".
    SendLaterText(String),
    /// Send although nothing is attached (handled by the app).
    SendAnyway,
    /// Send at this time (handled by the app).
    SendAt(chrono::DateTime<chrono::Local>),
    /// Move the message to a window of its own (handled by the app).
    PopOut,
    /// Show or hide the signing and encryption choices.
    ToggleSecurity,
    Sign(bool),
    Encrypt(bool),
    /// 0 OpenPGP, 1 S/MIME.
    Scheme(usize),
    /// Import a key from a file (handled by the app).
    ImportKey,
    /// Backspace was pressed (anywhere; acted on in an empty address input).
    Backspace,
    RemoveAttachment(usize),
    ToggleQuote,
    RemoveQuote,
}

/// Most providers refuse messages larger than this.
pub const MAX_ATTACHMENTS_BYTES: usize = 25 * 1024 * 1024;

/// A formatting button. The editor holds Markdown; sent mail gets HTML.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
    Bullets,
    Numbers,
    Quote,
    Outdent,
    Link,
}

const EMOJI: &[&str] = &[
    "😀", "😂", "😊", "😍", "😎", "🤔", "😅", "😢", "😮", "🙏", "👍", "👎", "👏", "🙌", "💪", "🎉",
    "🔥", "✅", "❌", "⚠️", "❤️", "💡", "📌", "📎", "📅", "⏰", "🚀", "☕", "🍕", "🎂",
];

/// Splits an address field into the finished addresses (each followed by a
/// comma or semicolon) and the one still being typed. Commas inside quotes
/// (`"Doe, Jane" <jane@x.org>`) or angle brackets do not split.
fn split_addresses(text: &str) -> (Vec<String>, String) {
    let mut done = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut bracket) = (false, false);
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted => bracket = true,
            '>' if !quoted => bracket = false,
            ',' | ';' if !quoted && !bracket => {
                let address = current.trim();
                if !address.is_empty() {
                    done.push(address.to_owned());
                }
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    (done, current.trim_start().to_owned())
}

/// A field's text holding `list` as finished addresses.
fn chips(list: &[mail_core::models::Address]) -> String {
    if list.is_empty() {
        String::new()
    } else {
        format!("{}, ", compose::format_addresses(list))
    }
}

/// The field's text from finished addresses and the one being typed.
fn join_addresses(done: &[String], typing: &str) -> String {
    if done.is_empty() {
        typing.to_owned()
    } else {
        format!("{}, {typing}", done.join(", "))
    }
}

/// The offered "Send later" times: in an hour, tomorrow morning and next
/// Monday morning (8:00).
fn send_later_choices(
    now: chrono::DateTime<chrono::Local>,
) -> Vec<(String, chrono::DateTime<chrono::Local>)> {
    use chrono::{Datelike, Duration, TimeZone};
    let morning = |days: i64| {
        let day = (now + Duration::days(days)).date_naive();
        chrono::Local
            .from_local_datetime(&day.and_hms_opt(8, 0, 0).expect("valid time"))
            .earliest()
    };
    let to_monday = (7 - i64::from(now.weekday().num_days_from_monday())).max(1);
    let mut out = vec![(fl!("send-in-hour"), now + Duration::hours(1))];
    out.extend(morning(1).map(|t| (fl!("send-tomorrow"), t)));
    out.extend(morning(to_monday).map(|t| (fl!("send-monday"), t)));
    out
}

/// A typed send time: `YYYY-MM-DD HH:MM`, or `HH:MM` for today (tomorrow
/// when already past). Only future times count.
fn parse_send_time(
    text: &str,
    now: chrono::DateTime<chrono::Local>,
) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::{Duration, NaiveDateTime, NaiveTime, TimeZone};
    let text = text.trim();
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
        .ok()
        .or_else(|| {
            let time = NaiveTime::parse_from_str(text, "%H:%M").ok()?;
            let today = now.date_naive().and_time(time);
            Some(if today > now.naive_local() {
                today
            } else {
                today + Duration::days(1)
            })
        })?;
    let at = chrono::Local.from_local_datetime(&naive).earliest()?;
    (at > now).then_some(at)
}

/// A toolbar button with an SVG shipped in the binary, drawn in the
/// theme's text colour like the theme's own symbolic icons.
fn bundled_tool<'a>(svg: &'static [u8], tip: String, format: Format) -> Element<'a, Msg> {
    let mut handle = icon::from_svg_bytes(svg);
    handle.symbolic = true;
    widget::button::icon(handle)
        .tooltip(tip)
        .on_press(Msg::Format(format))
        .into()
}

/// One header line of the composer: label, borderless input, extras.
fn field_row<'a>(name: String, input: Element<'a, Msg>) -> widget::Row<'a, Msg, cosmic::Theme> {
    let spacing = cosmic::theme::spacing();
    widget::row::with_capacity(3)
        .spacing(spacing.space_s)
        .align_y(Alignment::Center)
        .padding([spacing.space_xxs, spacing.space_m])
        .push(widget::text::body(name).width(Length::Fixed(64.0)))
        .push(input)
}

fn input<'a>(placeholder: String, value: &'a str, msg: fn(String) -> Msg) -> Element<'a, Msg> {
    widget::text_input(placeholder, value)
        .on_input(msg)
        .style(cosmic::theme::TextInput::Inline)
        .width(Length::Fill)
        .into()
}

/// The editor without a frame; the card around it is the frame.
/// The body's keys, less Ctrl+Enter: that sends (a shortcut), and the
/// editor would first put a line break where the cursor is.
fn body_keys(press: text_editor::KeyPress) -> Option<text_editor::Binding<Msg>> {
    use cosmic::iced::keyboard::{Key, key::Named};
    if press.modifiers.control() && press.key == Key::Named(Named::Enter) {
        return None;
    }
    text_editor::Binding::from_key_press(press)
}

fn editor_style(theme: &cosmic::Theme, _status: text_editor::Status) -> text_editor::Style {
    let cosmic = theme.cosmic();
    let on: cosmic::iced::Color = cosmic.background(theme.transparent).component.on.into();
    text_editor::Style {
        background: cosmic::iced::Color::TRANSPARENT.into(),
        border: cosmic::iced::Border::default(),
        placeholder: cosmic::iced::Color { a: 0.55, ..on },
        value: on,
        selection: cosmic.accent.base.into(),
    }
}

/// An address to send from, as listed under "From".
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sender {
    /// Index of its account.
    account: usize,
    /// An alias of the account; its own address when `None`.
    alias: Option<String>,
    /// Not (or no longer) one of the account's addresses: a saved message
    /// was written from it. Another must be picked before sending.
    gone: bool,
}

pub struct Composer {
    title: String,
    /// Each account's signature, by account index.
    signatures: Vec<String>,
    account_ids: Vec<AccountId>,
    /// The addresses it can go out from, and the one chosen.
    senders: Vec<Sender>,
    sender_labels: Vec<String>,
    sender: usize,
    to: String,
    cc: String,
    bcc: String,
    show_cc: bool,
    subject: String,
    body: Body,
    /// The misspelled word whose corrections are shown.
    correcting: Option<Correcting>,
    in_reply_to: Option<String>,
    references: Vec<String>,
    pub sending: bool,
    pub error: Option<String>,
    /// What the keyring says about signing and encrypting this message:
    /// (problem, text). Filled by the app after [`Composer::key_check`].
    pub key_note: Option<(bool, String)>,
    /// Message-ID of this message's draft; stable so saving replaces it.
    pub draft_id: String,
    /// When the draft was last saved to the server.
    pub saved_at: Option<chrono::DateTime<chrono::Local>>,
    /// Edited since the last save.
    pub dirty: bool,
    pub saving: bool,
    /// Formatted preview of the Markdown, while previewing.
    preview: Option<Vec<mail_core::document::Block>>,
    show_emoji: bool,
    paragraph_labels: Vec<String>,
    pub attachments: Vec<mail_core::models::OutgoingAttachment>,
    /// The address field being typed in, and suggestions for it.
    active_field: Option<AddressField>,
    /// The address input with keyboard focus.
    focused: Option<AddressField>,
    /// The address field a recipient is being dragged over.
    drop_hover: Option<AddressField>,
    /// When an address input last changed: a Backspace that just deleted
    /// the last letter must not also remove a recipient.
    last_typed: Option<std::time::Instant>,
    pub suggestions: Vec<mail_core::models::Address>,
    /// The replied-to or forwarded message, sent below the new text with
    /// its own formatting; shown folded under the editor.
    quote: Option<compose::Quote>,
    show_quote: bool,
    /// The "Send later" choices are shown.
    send_later: bool,
    /// Shown in a window of its own.
    pub windowed: bool,
    /// Sign / encrypt when sent, with OpenPGP or S/MIME.
    pub sign: bool,
    pub encrypt: bool,
    scheme: mail_core::crypto::Scheme,
    scheme_labels: Vec<String>,
    show_security: bool,
    send_later_text: String,
    /// The text mentions an attachment and there is none: asked when it
    /// was to be sent like this.
    asking: Option<SendTime>,
    /// Asked before, and it is fine.
    nothing_to_attach: bool,
}

/// When a message is to be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendTime {
    Now,
    At(chrono::DateTime<chrono::Local>),
}

/// A misspelled word and, once found, what it may have been.
struct Correcting {
    misspelled: Misspelled,
    /// They are being looked for.
    asked: bool,
    found: Option<Vec<String>>,
}

/// The data type of a recipient chip dragged between address fields: its
/// field (to, cc or bcc), a line break, then the address as in the field.
pub const RECIPIENT_MIME: &str = "application/x-postnova-recipient";

/// A recipient chip being dragged: to another field, where it moves, or
/// out to another app as text.
#[derive(Clone)]
struct RecipientDrag {
    field: AddressField,
    /// The address as it is in the field.
    raw: String,
    /// The address as shown: name and email.
    shown: String,
}

impl cosmic::iced::clipboard::mime::AsMimeTypes for RecipientDrag {
    fn available(&self) -> std::borrow::Cow<'static, [String]> {
        std::borrow::Cow::Owned(vec![
            RECIPIENT_MIME.to_owned(),
            "text/plain;charset=utf-8".to_owned(),
            "text/plain".to_owned(),
        ])
    }

    fn as_bytes(&self, mime_type: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
        let text = if mime_type == RECIPIENT_MIME {
            let field = match self.field {
                AddressField::To => "to",
                AddressField::Cc => "cc",
                AddressField::Bcc => "bcc",
            };
            format!("{field}\n{}", self.raw)
        } else if mime_type.starts_with("text/plain") {
            self.shown.clone()
        } else {
            return None;
        };
        Some(std::borrow::Cow::Owned(text.into_bytes()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressField {
    To,
    Cc,
    Bcc,
}

/// What to look up in the keyring for a message about to be signed or
/// encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCheck {
    scheme: mail_core::crypto::Scheme,
    sign: bool,
    encrypt: bool,
    me: String,
    recipients: Vec<String>,
}

impl KeyCheck {
    /// Asks GnuPG (blocking: run off the UI thread). Returns (problem, text).
    /// With `service`, missing OpenPGP keys of recipients are looked for
    /// (Autocrypt, then Web Key Directories) before giving up.
    pub fn run(&self, service: Option<&mail_core::MailService>) -> (bool, String) {
        use mail_core::crypto::{Gpg, Scheme};
        let gpg = Gpg::default();
        if !gpg.available(self.scheme) {
            let program = match self.scheme {
                Scheme::Pgp => "GnuPG (gpg)",
                Scheme::Smime => "GnuPG S/MIME (gpgsm)",
            };
            return (true, fl!("keys-no-gpg", program = program));
        }
        if self.sign && !gpg.has_secret_key(self.scheme, &self.me) {
            return (true, fl!("keys-no-own-secret", email = self.me.clone()));
        }
        if self.encrypt {
            if !gpg
                .missing_keys(self.scheme, std::slice::from_ref(&self.me))
                .is_empty()
            {
                return (true, fl!("keys-no-own-public", email = self.me.clone()));
            }
            let mut missing = gpg.missing_keys(self.scheme, &self.recipients);
            let mut found = Vec::new();
            if let (Some(service), Scheme::Pgp, false) = (service, self.scheme, missing.is_empty())
            {
                found = service.find_keys(&gpg, &missing);
                missing = gpg.missing_keys(self.scheme, &self.recipients);
            }
            let found = if found.is_empty() {
                String::new()
            } else {
                fl!("keys-found", emails = found.join(", ")) + " "
            };
            if !missing.is_empty() {
                return (
                    true,
                    found + &fl!("keys-missing", emails = missing.join(", ")),
                );
            }
            return (false, found + &fl!("keys-ok"));
        }
        (false, fl!("keys-ok"))
    }
}

impl Composer {
    /// What to check in the keyring, when signing or encrypting is chosen.
    pub fn key_check(&self, me: &str) -> Option<KeyCheck> {
        if !self.sign && !self.encrypt {
            return None;
        }
        let mut recipients: Vec<String> = [&self.to, &self.cc, &self.bcc]
            .into_iter()
            .flat_map(|field| compose::parse_addresses(field).unwrap_or_default())
            .map(|a| a.email)
            .filter(|e| !e.eq_ignore_ascii_case(me))
            .collect();
        recipients.sort_unstable_by_key(|e| e.to_lowercase());
        recipients.dedup_by_key(|e| e.to_lowercase());
        Some(KeyCheck {
            scheme: self.scheme,
            sign: self.sign,
            encrypt: self.encrypt,
            me: me.to_owned(),
            recipients,
        })
    }

    /// A composer for `draft`, sending from `from` (or the first account).
    /// A composer for `draft` with the sending account's signature added.
    pub fn new(title: String, accounts: &[Account], from: Option<AccountId>, draft: Draft) -> Self {
        Self::build(title, accounts, from, draft, true)
    }

    fn build(
        title: String,
        accounts: &[Account],
        from: Option<AccountId>,
        mut draft: Draft,
        sign: bool,
    ) -> Self {
        let account = from
            .and_then(|id| accounts.iter().position(|a| a.id == id))
            .unwrap_or(0);
        let signatures: Vec<String> = accounts
            .iter()
            .map(|a| a.config.signature.clone())
            .collect();
        if sign && let Some(signature) = signatures.get(account) {
            draft.body = compose::place_signature(&draft.body, "", signature);
        }
        // Each account's own address, then its aliases.
        let mut senders = Vec::new();
        let mut sender_labels = Vec::new();
        for (i, a) in accounts.iter().enumerate() {
            let aliases = a.config.aliases.iter().map(|a| Some(a.email.clone()));
            for alias in std::iter::once(None).chain(aliases) {
                if let Some(shown) = a.config.sender(alias.as_deref()) {
                    sender_labels.push(compose::format_address(&shown));
                    senders.push(Sender {
                        account: i,
                        alias,
                        gone: false,
                    });
                }
            }
        }
        let sender = senders
            .iter()
            .position(|s| s.account == account)
            .unwrap_or(0);
        Self {
            signatures,
            title,
            account_ids: accounts.iter().map(|a| a.id).collect(),
            senders,
            sender_labels,
            sender,
            show_cc: !draft.cc.is_empty() || !draft.bcc.is_empty(),
            // Ending with a comma: every given address shows as a chip.
            to: chips(&draft.to),
            cc: chips(&draft.cc),
            bcc: chips(&draft.bcc),
            subject: draft.subject,
            body: Body::with_text(&draft.body),
            correcting: None,
            in_reply_to: draft.in_reply_to,
            references: draft.references,
            sending: false,
            error: None,
            key_note: None,
            draft_id: new_draft_id(
                accounts
                    .get(account)
                    .map(|a| a.config.email.as_str())
                    .unwrap_or("localhost"),
            ),
            saved_at: None,
            dirty: false,
            saving: false,
            preview: None,
            show_emoji: false,
            attachments: Vec::new(),
            active_field: None,
            focused: None,
            drop_hover: None,
            last_typed: None,
            suggestions: Vec::new(),
            quote: draft.quote,
            show_quote: false,
            send_later: false,
            windowed: false,
            sign: false,
            encrypt: false,
            scheme: mail_core::crypto::Scheme::Pgp,
            scheme_labels: vec![fl!("openpgp"), fl!("smime")],
            show_security: false,
            send_later_text: String::new(),
            asking: None,
            nothing_to_attach: false,
            paragraph_labels: vec![
                fl!("paragraph-normal"),
                fl!("heading-1"),
                fl!("heading-2"),
                fl!("heading-3"),
            ],
        }
    }

    /// Reopens a saved draft: saving again replaces it.
    pub fn from_saved(
        accounts: &[Account],
        from: AccountId,
        draft: Draft,
        draft_id: String,
        sender: &str,
    ) -> Self {
        // A saved draft already has its signature.
        let mut composer = Self::build(fl!("edit-draft"), accounts, Some(from), draft, false);
        composer.draft_id = draft_id;
        composer.saved_at = Some(chrono::Local::now());
        let own = accounts
            .iter()
            .any(|a| a.id == from && a.config.email.eq_ignore_ascii_case(sender));
        composer.send_from((!own && !sender.is_empty()).then_some(sender));
        composer
    }

    /// Picks the account's alias to send from; `None` leaves its own
    /// address. One the account does not have is shown as such, and is
    /// not replaced by another without the user.
    pub fn send_from(&mut self, alias: Option<&str>) {
        let Some(alias) = alias else { return };
        let Some(account) = self.senders.get(self.sender).map(|s| s.account) else {
            return;
        };
        let known = self.senders.iter().position(|s| {
            s.account == account
                && s.alias
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(alias))
        });
        self.sender = known.unwrap_or_else(|| {
            self.senders.push(Sender {
                account,
                alias: Some(alias.to_owned()),
                gone: true,
            });
            self.sender_labels
                .push(fl!("sender-removed", address = alias));
            self.senders.len() - 1
        });
    }

    /// The alias it goes out from, when not the account's own address.
    pub fn alias(&self) -> Option<&str> {
        self.senders.get(self.sender)?.alias.as_deref()
    }

    /// Index of the sending account.
    fn account(&self) -> usize {
        self.senders.get(self.sender).map_or(0, |s| s.account)
    }

    /// Reopens a message taken back from the outbox, as it was written
    /// (signature included, attachments kept).
    pub fn from_outgoing(accounts: &[Account], from: AccountId, out: Outgoing) -> Self {
        let draft = Draft {
            to: out.to,
            cc: out.cc,
            bcc: out.bcc,
            subject: out.subject,
            body: out.text,
            in_reply_to: out.in_reply_to,
            references: out.references,
            quote: None,
        };
        let mut composer = Self::build(fl!("edit-scheduled"), accounts, Some(from), draft, false);
        if let Some(id) = out.draft_id {
            // Its saved draft is replaced by the next save, and removed when sent.
            composer.draft_id = id;
            composer.saved_at = Some(chrono::Local::now());
        }
        composer.send_from(out.from.as_deref());
        composer.attachments = out.attachments;
        composer.sign = out.sign;
        composer.encrypt = out.encrypt;
        composer.scheme = out.scheme;
        composer
    }

    /// The draft as it stands, for saving (recipients may be missing).
    pub fn draft(&self) -> Result<(AccountId, Outgoing), String> {
        let field = |label: String, value: &str| {
            compose::parse_addresses(value)
                .map_err(|bad| fl!("error-address", field = label, value = bad))
        };
        let account = *self
            .account_ids
            .get(self.account())
            .ok_or_else(|| fl!("error-no-account"))?;
        Ok((
            account,
            Outgoing {
                from: self.alias().map(str::to_owned),
                to: field(fl!("to"), &self.to)?,
                cc: field(fl!("cc"), &self.cc)?,
                bcc: field(fl!("bcc"), &self.bcc)?,
                subject: self.subject.trim().to_owned(),
                text: self.parts().0,
                in_reply_to: self.in_reply_to.clone(),
                references: self.references.clone(),
                draft_id: None,
                html: self.parts().1,
                attachments: self.attachments.clone(),
                calendar: None,
                ..Default::default()
            },
        ))
    }

    /// The plain text and, for formatted text or an HTML original, the
    /// HTML to send: the new text followed by the quoted message.
    fn parts(&self) -> (String, Option<String>) {
        compose::assemble(&self.body.text(), self.quote.as_ref())
    }

    fn paste(&mut self, text: &str) {
        self.body
            .perform(text_editor::Action::Edit(text_editor::Edit::Paste(
                std::sync::Arc::new(text.to_owned()),
            )));
    }

    /// Wraps the selection in `before`/`after`, or inserts both and puts
    /// the cursor between them.
    fn wrap(&mut self, before: &str, after: &str) {
        match self.body.selection() {
            Some(selected) => self.paste(&format!("{before}{selected}{after}")),
            None => {
                self.paste(&format!("{before}{after}"));
                for _ in 0..after.chars().count() {
                    self.body
                        .perform(text_editor::Action::Move(text_editor::Motion::Left));
                }
            }
        }
    }

    /// Replaces the Markdown block marker at the start of the current line.
    fn set_line_prefix(&mut self, prefix: &str) {
        let line_no = self.body.cursor().position.line;
        let line = self
            .body
            .line(line_no)
            .map(|l| l.text.to_string())
            .unwrap_or_default();
        let trimmed = line.trim_start();
        let marker_len = ["### ", "## ", "# ", "- ", "> "]
            .iter()
            .find(|m| trimmed.starts_with(*m))
            .map(|m| m.len())
            .or_else(|| {
                let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
                (digits > 0 && trimmed[digits..].starts_with(". ")).then_some(digits + 2)
            })
            .unwrap_or(0);
        self.body
            .perform(text_editor::Action::Move(text_editor::Motion::Home));
        for _ in 0..(line.len() - trimmed.len() + marker_len) {
            self.body
                .perform(text_editor::Action::Edit(text_editor::Edit::Delete));
        }
        if !prefix.is_empty() {
            self.paste(&format!("{prefix} "));
        }
        self.body
            .perform(text_editor::Action::Move(text_editor::Motion::End));
    }

    fn apply(&mut self, format: Format) {
        match format {
            Format::Bold => self.wrap("**", "**"),
            Format::Italic => self.wrap("*", "*"),
            Format::Underline => self.wrap("<u>", "</u>"),
            Format::Strike => self.wrap("~~", "~~"),
            Format::Code => self.wrap("`", "`"),
            Format::Bullets => self.set_line_prefix("-"),
            Format::Numbers => self.set_line_prefix("1."),
            Format::Quote => self.set_line_prefix(">"),
            Format::Outdent => self.set_line_prefix(""),
            Format::Link => match self.body.selection() {
                Some(text) => self.paste(&format!("[{text}](https://)")),
                None => self.paste("[link](https://)"),
            },
        }
    }

    fn field_mut(&mut self, field: AddressField) -> &mut String {
        match field {
            AddressField::To => &mut self.to,
            AddressField::Cc => &mut self.cc,
            AddressField::Bcc => &mut self.bcc,
        }
    }

    fn type_address(&mut self, field: AddressField, typed: &str) {
        let text = self.field_mut(field);
        let (done, _) = split_addresses(text);
        *text = join_addresses(&done, typed);
        self.active_field = Some(field);
        self.last_typed = Some(std::time::Instant::now());
    }

    /// Backspace in an empty address input removes its last recipient.
    fn backspace(&mut self) -> bool {
        const SETTLE: std::time::Duration = std::time::Duration::from_millis(150);
        let Some(field) = self.focused else {
            return false;
        };
        if self.last_typed.is_some_and(|t| t.elapsed() < SETTLE) {
            return false;
        }
        let text = self.field_mut(field);
        let (mut done, typing) = split_addresses(text);
        if !typing.is_empty() || done.pop().is_none() {
            return false;
        }
        *text = join_addresses(&done, "");
        true
    }

    /// Adds what was dropped on `field`. A chip dragged from another field
    /// moves: it leaves that field. Text from other apps may hold several
    /// addresses, separated by commas, semicolons or lines.
    fn drop_address(&mut self, field: AddressField, mime: &str, data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        let (from, addresses) = if mime == RECIPIENT_MIME {
            let Some((from, raw)) = text.split_once('\n') else {
                return;
            };
            let from = match from {
                "to" => AddressField::To,
                "cc" => AddressField::Cc,
                "bcc" => AddressField::Bcc,
                _ => return,
            };
            if from == field {
                return;
            }
            (Some(from), vec![raw.trim().to_owned()])
        } else {
            let lines = text.replace(['\r', '\n'], ",");
            let (mut done, typing) = split_addresses(&lines);
            done.push(typing);
            done.retain(|a| a.contains('@'));
            (None, done)
        };
        if addresses.is_empty() {
            return;
        }
        if let Some(from) = from {
            let source = self.field_mut(from);
            let (mut done, typing) = split_addresses(source);
            let Some(i) = done.iter().position(|a| *a == addresses[0]) else {
                return;
            };
            done.remove(i);
            *source = join_addresses(&done, &typing);
        }
        let target = self.field_mut(field);
        let (mut done, typing) = split_addresses(target);
        let have = |list: &[String], a: &str| {
            let email = |s: &str| {
                compose::parse_addresses(s)
                    .ok()
                    .and_then(|l| l.into_iter().next())
                    .map(|a| a.email.to_lowercase())
            };
            let new = email(a);
            new.is_some() && list.iter().any(|b| email(b) == new)
        };
        for a in addresses {
            if !have(&done, &a) {
                done.push(a);
            }
        }
        *target = join_addresses(&done, &typing);
        if field == AddressField::Cc || field == AddressField::Bcc {
            self.show_cc = true;
        }
    }

    /// Recipient chips and the input for the next address.
    fn address_field<'a>(
        &'a self,
        field: AddressField,
        placeholder: String,
        msg: fn(String) -> Msg,
    ) -> Element<'a, Msg> {
        let spacing = cosmic::theme::spacing();
        let text = match field {
            AddressField::To => &self.to,
            AddressField::Cc => &self.cc,
            AddressField::Bcc => &self.bcc,
        };
        let (done, typing) = split_addresses(text);
        let input = widget::text_input(
            if done.is_empty() {
                placeholder
            } else {
                String::new()
            },
            typing,
        )
        .on_input(msg)
        .on_submit(|_| Msg::SubmitAddress)
        .on_focus(Msg::AddressFocus(field, true))
        .on_unfocus(Msg::AddressFocus(field, false))
        .style(cosmic::theme::TextInput::Inline)
        .width(Length::Fill);
        // Chips from another field, or addresses from other apps, can be
        // dropped here; the field lights up while one is over it.
        let hover = self.drop_hover == Some(field);
        let droppable = move |content: Element<'a, Msg>| -> Element<'a, Msg> {
            let content = widget::container(content)
                .padding([2, spacing.space_xxs])
                .width(Length::Fill)
                .class(cosmic::theme::Container::custom(
                    move |theme: &cosmic::Theme| {
                        let cosmic = theme.cosmic();
                        let accent: cosmic::iced::Color = cosmic.accent.base.into();
                        cosmic::iced::widget::container::Style {
                            background: hover
                                .then(|| cosmic::iced::Color { a: 0.12, ..accent }.into()),
                            border: cosmic::iced::Border {
                                color: if hover {
                                    accent
                                } else {
                                    cosmic::iced::Color::TRANSPARENT
                                },
                                width: 1.0,
                                radius: cosmic.corner_radii.radius_s.into(),
                            },
                            ..Default::default()
                        }
                    },
                ));
            widget::dnd_destination(
                content,
                vec![
                    RECIPIENT_MIME.into(),
                    "text/plain;charset=utf-8".into(),
                    "text/plain".into(),
                ],
            )
            .on_enter(move |_x, _y, _mimes| Msg::DropHover(Some(field)))
            .on_leave(|| Msg::DropHover(None))
            .on_finish(move |mime, data, _action, _x, _y| Msg::AddressDropped(field, mime, data))
            .into()
        };
        if done.is_empty() {
            return droppable(input.into());
        }
        let chips: Vec<Element<'a, Msg>> = done
            .iter()
            .enumerate()
            .map(|(i, raw)| {
                // A name when there is one; the full address on hover.
                let parsed = compose::parse_addresses(raw).ok().and_then(|list| {
                    let a = list.into_iter().next()?;
                    let label = a
                        .name
                        .clone()
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| a.email.clone());
                    Some((label, compose::format_address(&a)))
                });
                let (label, full) = parsed.unwrap_or_else(|| (raw.clone(), raw.clone()));
                // Clicking the name copies the address; the chip can be
                // dragged to another field, or out to another app.
                let name = widget::button::custom(widget::text::body(label.clone()))
                    .class(cosmic::theme::Button::Text)
                    .padding(0)
                    .on_press(Msg::CopyAddress(full.clone()));
                let chip = widget::container(
                    widget::row::with_capacity(2)
                        .spacing(spacing.space_xxs)
                        .align_y(Alignment::Center)
                        .push(widget::tooltip(
                            name,
                            widget::text::caption(full.clone()),
                            widget::tooltip::Position::Bottom,
                        ))
                        .push(
                            widget::button::icon(icon::from_name("window-close-symbolic"))
                                .extra_small()
                                .on_press(Msg::RemoveAddress(field, i)),
                        ),
                )
                .padding([2, spacing.space_xxs, 2, spacing.space_xs])
                .class(cosmic::theme::Container::Secondary);
                let drag = RecipientDrag {
                    field,
                    raw: raw.clone(),
                    shown: full,
                };
                widget::dnd_source::<Msg, RecipientDrag>(chip)
                    .drag_content(move || drag.clone())
                    .drag_icon(move |offset| {
                        let icon: Element<'static, ()> =
                            widget::container(widget::text::body(label.clone()))
                                .padding([2, spacing.space_xs])
                                .class(cosmic::theme::Container::Secondary)
                                .into();
                        // The picture's own state: a container shares its
                        // text's, which the text needs to lay itself out.
                        let state = icon.as_widget().state();
                        (icon, state, offset)
                    })
                    .into()
            })
            .collect();
        droppable(
            widget::column::with_capacity(2)
                .spacing(spacing.space_xxs)
                .push(
                    widget::flex_row(chips)
                        .row_spacing(spacing.space_xxs)
                        .column_spacing(spacing.space_xxs),
                )
                .push(input)
                .into(),
        )
    }

    /// The partly typed address in the active field, to look up.
    pub fn address_query(&self) -> Option<String> {
        let text = match self.active_field? {
            AddressField::To => &self.to,
            AddressField::Cc => &self.cc,
            AddressField::Bcc => &self.bcc,
        };
        let token = text.rsplit([',', ';']).next().unwrap_or("").trim();
        (token.chars().count() >= 2).then(|| token.to_owned())
    }

    /// Everyone already in To, Cc or Bcc (lowercase), to leave out of suggestions.
    pub fn chosen_addresses(&self) -> Vec<String> {
        [&self.to, &self.cc, &self.bcc]
            .iter()
            .flat_map(|f| compose::parse_addresses(f).unwrap_or_default())
            .map(|a| a.email.to_lowercase())
            .collect()
    }

    /// Replaces the partly typed address with the chosen suggestion.
    fn take_suggestion(&mut self, index: usize) {
        let (Some(field), Some(address)) =
            (self.active_field, self.suggestions.get(index).cloned())
        else {
            return;
        };
        let text = self.field_mut(field);
        let keep = text
            .rfind([',', ';'])
            .map(|i| text[..=i].to_owned())
            .unwrap_or_default();
        let prefix = if keep.is_empty() {
            String::new()
        } else {
            format!("{} ", keep.trim_end())
        };
        *text = format!("{prefix}{}, ", compose::format_address(&address));
        self.suggestions.clear();
        self.dirty = true;
    }

    /// Suggestions shown under `field`, if it is the one being typed in.
    fn suggestion_list(&self, field: AddressField) -> Option<Element<'_, Msg>> {
        if self.active_field != Some(field) || self.suggestions.is_empty() {
            return None;
        }
        let spacing = cosmic::theme::spacing();
        let mut list = widget::column::with_capacity(self.suggestions.len()).spacing(2);
        for (i, a) in self.suggestions.iter().enumerate() {
            let label = match a.name.as_deref().filter(|n| !n.is_empty()) {
                Some(name) => format!("{name}  <{}>", a.email),
                None => a.email.clone(),
            };
            list = list.push(
                widget::button::custom(widget::text::body(label))
                    .class(cosmic::theme::Button::MenuItem)
                    .padding([spacing.space_xxs, spacing.space_s])
                    .width(Length::Fill)
                    .on_press(Msg::Suggestion(i)),
            );
        }
        Some(
            widget::container(list)
                .padding([
                    spacing.space_xxs,
                    spacing.space_m,
                    spacing.space_xxs,
                    64 + spacing.space_m + spacing.space_s,
                ])
                .into(),
        )
    }

    /// Adds files, refusing any that would push the total over the limit.
    pub fn add_attachments(&mut self, files: Vec<mail_core::models::OutgoingAttachment>) {
        let mut total: usize = self.attachments.iter().map(|a| a.data.len()).sum();
        for file in files {
            if total + file.data.len() > MAX_ATTACHMENTS_BYTES {
                self.error = Some(fl!("attachments-too-large", name = file.name.clone()));
                continue;
            }
            total += file.data.len();
            self.attachments.push(file);
            self.asking = None;
            self.dirty = true;
        }
    }

    /// The account the message goes out from.
    pub fn account_id(&self) -> Option<AccountId> {
        self.account_ids.get(self.account()).copied()
    }

    /// Checks spelling with this from now on.
    pub fn set_checker(&mut self, checker: Option<&Arc<Checker>>) {
        let same = match (self.body.checker(), checker) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same {
            self.body.set_checker(checker.cloned());
            self.correcting = None;
        }
    }

    /// A misspelled word whose corrections are to be looked for (once),
    /// and where.
    pub fn corrections_wanted(&mut self) -> Option<(Arc<Checker>, String)> {
        let correcting = self.correcting.as_mut().filter(|c| !c.asked)?;
        correcting.asked = true;
        Some((
            self.body.checker()?.clone(),
            correcting.misspelled.word.clone(),
        ))
    }

    /// The menu under a misspelled word.
    fn corrections(correcting: &Correcting) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let note = |text: String| {
            widget::container(widget::text::body(text))
                .padding([spacing.space_xxs, spacing.space_s])
        };
        let item = |text: Element<'static, Msg>, msg: Msg| {
            widget::button::custom(text)
                .class(cosmic::theme::Button::MenuItem)
                .width(Length::Fill)
                .padding([spacing.space_xxs, spacing.space_s])
                .on_press(msg)
        };
        let mut menu = widget::column::with_capacity(8);
        match &correcting.found {
            None => menu = menu.push(note(fl!("spelling-searching"))),
            Some(found) if found.is_empty() => {
                menu = menu.push(note(fl!("spelling-no-suggestions")));
            }
            Some(found) => {
                for (i, word) in found.iter().enumerate() {
                    menu = menu.push(item(
                        widget::text::heading(word.clone()).into(),
                        Msg::Correct(i),
                    ));
                }
            }
        }
        let menu = menu
            .push(
                widget::container(widget::divider::horizontal::light())
                    .padding([spacing.space_xxxs, 0]),
            )
            .push(item(
                widget::text::body(fl!("spelling-add")).into(),
                Msg::LearnWord(true),
            ))
            .push(item(
                widget::text::body(fl!("spelling-ignore")).into(),
                Msg::LearnWord(false),
            ));
        widget::container(menu)
            .width(Length::Fixed(240.0))
            .padding(spacing.space_xxs)
            .class(cosmic::theme::Container::Dropdown)
            .into()
    }

    pub fn update(&mut self, msg: Msg) {
        // Key and focus events come without the user doing anything to the
        // message itself: they change no error or draft state on their own.
        match msg {
            Msg::Backspace => {
                if self.backspace() {
                    self.dirty = true;
                }
                return;
            }
            Msg::AddressFocus(field, focused) => {
                if focused {
                    self.focused = Some(field);
                } else if self.focused == Some(field) {
                    self.focused = None;
                }
                return;
            }
            Msg::DropHover(field) => {
                self.drop_hover = field;
                return;
            }
            Msg::Corrections(word, found) => {
                if let Some(correcting) = &mut self.correcting
                    && correcting.misspelled.word == word
                {
                    correcting.found = Some(found);
                }
                return;
            }
            _ => {}
        }
        self.error = None;
        // The menu goes with whatever is done next.
        let correcting = self.correcting.take();
        let edits = match &msg {
            Msg::Edit(action) => action.is_edit(),
            Msg::Correct(_) => true,
            Msg::Format(_) | Msg::Paragraph(_) | Msg::Emoji(_) => true,
            Msg::Account(_) | Msg::To(_) | Msg::Cc(_) | Msg::Bcc(_) | Msg::Subject(_) => true,
            Msg::RemoveAddress(..) | Msg::AddressDropped(..) => true,
            _ => false,
        };
        if edits {
            self.dirty = true;
            self.asking = None;
        }
        match msg {
            Msg::Account(i) => {
                // Swap the signature for the new account's.
                let previous = self
                    .signatures
                    .get(self.account())
                    .cloned()
                    .unwrap_or_default();
                self.sender = i;
                let next = self
                    .signatures
                    .get(self.account())
                    .cloned()
                    .unwrap_or_default();
                if previous != next {
                    let body = compose::place_signature(&self.body.text(), &previous, &next);
                    self.body.set_text(&body);
                }
            }
            // The input holds only the address being typed; the chips
            // before it are kept.
            Msg::To(v) => self.type_address(AddressField::To, &v),
            Msg::Cc(v) => self.type_address(AddressField::Cc, &v),
            Msg::Bcc(v) => self.type_address(AddressField::Bcc, &v),
            // Handled above.
            Msg::Backspace | Msg::AddressFocus(..) | Msg::DropHover(_) => {}
            Msg::ToggleSendLater => self.send_later = !self.send_later,
            Msg::SendLaterText(text) => self.send_later_text = text,
            // Handled by the app.
            Msg::SendAt(_) | Msg::PopOut | Msg::FilesDropped(_) | Msg::CopyAddress(_) => {}
            Msg::AddressDropped(field, mime, data) => {
                self.drop_hover = None;
                self.drop_address(field, &mime, &data);
            }
            Msg::ToggleSecurity => self.show_security = !self.show_security,
            Msg::Sign(on) => self.sign = on,
            Msg::Encrypt(on) => self.encrypt = on,
            Msg::Scheme(i) => {
                self.scheme = if i == 1 {
                    mail_core::crypto::Scheme::Smime
                } else {
                    mail_core::crypto::Scheme::Pgp
                };
            }
            Msg::RemoveAddress(field, index) => {
                let text = self.field_mut(field);
                let (mut done, typing) = split_addresses(text);
                if index < done.len() {
                    done.remove(index);
                    *text = join_addresses(&done, &typing);
                }
            }
            Msg::Suggestion(i) => self.take_suggestion(i),
            Msg::SubmitAddress => self.take_suggestion(0),
            Msg::ShowCc => self.show_cc = true,
            Msg::Subject(v) => self.subject = v,
            Msg::Edit(action) => self.body.perform(action),
            Msg::Misspelled(misspelled) => {
                self.correcting = misspelled.map(|misspelled| Correcting {
                    misspelled,
                    asked: false,
                    found: None,
                });
            }
            Msg::Correct(i) => {
                if let Some(Correcting {
                    misspelled,
                    found: Some(found),
                    ..
                }) = correcting
                    && let Some(text) = found.get(i)
                {
                    self.body.replace(misspelled.line, misspelled.range, text);
                }
            }
            Msg::LearnWord(keep) => {
                if let (Some(correcting), Some(checker)) = (correcting, self.body.checker()) {
                    let word = &correcting.misspelled.word;
                    if !keep {
                        checker.ignore(word);
                    } else if let Err(e) = checker.add(word) {
                        self.error = Some(fl!("spelling-not-added", error = e.to_string()));
                    }
                    self.body.check();
                }
            }
            // Handled above.
            Msg::Corrections(..) | Msg::CloseCorrections => {}
            // Handled by the app.
            Msg::Send | Msg::SendAnyway | Msg::Discard | Msg::SaveDraft => {}
            Msg::Format(format) => {
                self.apply(format);
                self.dirty = true;
            }
            Msg::Paragraph(level) => {
                self.set_line_prefix(&"#".repeat(level));
                self.dirty = true;
            }
            Msg::TogglePreview => {
                self.preview = match self.preview {
                    Some(_) => None,
                    None => Some(mail_core::document::from_html(
                        &mail_core::compose::markdown_to_html(&self.body.text()),
                    )),
                };
            }
            Msg::ToggleEmoji => self.show_emoji = !self.show_emoji,
            Msg::Ignore | Msg::Attach | Msg::ImportKey => {}
            Msg::ToggleQuote => self.show_quote = !self.show_quote,
            Msg::RemoveQuote => {
                self.quote = None;
                self.dirty = true;
            }
            Msg::RemoveAttachment(i) => {
                if i < self.attachments.len() {
                    self.attachments.remove(i);
                    self.dirty = true;
                }
            }
            Msg::Emoji(e) => {
                self.paste(e);
                self.dirty = true;
            }
        }
    }

    /// Whether discarding would lose anything typed.
    /// Puts `text` at the start of the message, before the signature (the
    /// chat view's reply bar).
    pub fn begin_with(&mut self, text: &str) {
        let rest = self.body.text();
        self.body.set_text(&format!("{}{rest}", text.trim_end()));
        self.dirty = true;
    }

    pub fn is_blank(&self) -> bool {
        self.to.trim().is_empty()
            && self.subject.trim().is_empty()
            && self.body.text().trim().is_empty()
    }

    /// The account to send from and the message, or what is wrong.
    /// Worth a draft when replaced by another message: edited since the
    /// last save, or never saved and addressed, titled or with files (a
    /// blank message holding only the signature is not).
    pub fn worth_keeping(&self) -> bool {
        self.dirty
            || (self.saved_at.is_none()
                && (!self.to.trim().is_empty()
                    || !self.cc.trim().is_empty()
                    || !self.bcc.trim().is_empty()
                    || !self.subject.trim().is_empty()
                    || !self.attachments.is_empty()))
    }

    /// Whether to ask before sending: the text says something is attached,
    /// and nothing is. The question then shows above the footer.
    pub fn asks_for_attachment(&mut self, when: SendTime) -> bool {
        let missing = !self.nothing_to_attach
            && self.attachments.is_empty()
            && compose::mentions_attachment(&self.body.text());
        self.asking = missing.then_some(when);
        missing
    }

    /// The question was answered with "Send anyway": when to send.
    pub fn send_anyway(&mut self) -> Option<SendTime> {
        let when = self.asking.take()?;
        self.nothing_to_attach = true;
        Some(when)
    }

    pub fn outgoing(&self) -> Result<(AccountId, Outgoing), String> {
        let field = |label: String, value: &str| {
            compose::parse_addresses(value)
                .map_err(|bad| fl!("error-address", field = label, value = bad))
        };
        let to = field(fl!("to"), &self.to)?;
        let cc = field(fl!("cc"), &self.cc)?;
        let bcc = field(fl!("bcc"), &self.bcc)?;
        if to.is_empty() && cc.is_empty() && bcc.is_empty() {
            return Err(fl!("error-no-recipients"));
        }
        if let Some(gone) = self.senders.get(self.sender).filter(|s| s.gone) {
            return Err(fl!(
                "error-sender-removed",
                address = gone.alias.clone().unwrap_or_default()
            ));
        }
        let account = *self
            .account_ids
            .get(self.account())
            .ok_or_else(|| fl!("error-no-account"))?;
        Ok((
            account,
            Outgoing {
                from: self.alias().map(str::to_owned),
                to,
                cc,
                bcc,
                subject: self.subject.trim().to_owned(),
                text: self.parts().0,
                in_reply_to: self.in_reply_to.clone(),
                references: self.references.clone(),
                draft_id: self.saved_at.is_some().then(|| self.draft_id.clone()),
                html: self.parts().1,
                attachments: self.attachments.clone(),
                calendar: None,
                sign: self.sign,
                encrypt: self.encrypt,
                scheme: self.scheme,
            },
        ))
    }

    /// "Send later" choices: common times, or a typed one.
    fn send_later_view(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let now = chrono::Local::now();
        let mut choices: Vec<Element<'_, Msg>> = send_later_choices(now)
            .into_iter()
            .map(|(label, at)| {
                widget::button::standard(format!("{label} · {}", at.format("%a %H:%M")))
                    .on_press(Msg::SendAt(at))
                    .into()
            })
            .collect();
        let typed = parse_send_time(&self.send_later_text, now);
        choices.push(
            widget::text_input(fl!("send-later-placeholder"), &self.send_later_text)
                .on_input(Msg::SendLaterText)
                .on_submit_maybe(typed.map(|at| move |_| Msg::SendAt(at)))
                .width(Length::Fixed(180.0))
                .into(),
        );
        choices.push(
            widget::button::suggested(fl!("schedule"))
                .on_press_maybe(typed.map(Msg::SendAt))
                .into(),
        );
        widget::container(
            widget::flex_row(choices)
                .row_spacing(spacing.space_xxs)
                .column_spacing(spacing.space_xs),
        )
        .padding([spacing.space_xs, spacing.space_m])
        .into()
    }

    /// The quoted original under the editor: a folded bar that shows the
    /// quote's text when opened, and a button to leave it out.
    fn quote_view<'a>(&'a self, quote: &'a compose::Quote) -> Element<'a, Msg> {
        let spacing = cosmic::theme::spacing();
        let first_line = quote
            .text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        let bar = widget::row::with_capacity(4)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(
                widget::button::icon(icon::from_name(if self.show_quote {
                    "pan-down-symbolic"
                } else {
                    "pan-end-symbolic"
                }))
                .extra_small()
                .on_press(Msg::ToggleQuote),
            )
            .push(
                widget::column::with_capacity(2)
                    .push(widget::text::caption_heading(if quote.html.is_some() {
                        fl!("quoted-with-formatting")
                    } else {
                        fl!("quoted-message")
                    }))
                    .push(
                        widget::text::caption(first_line)
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .width(Length::Fill),
            )
            .push(widget::button::text(fl!("remove-quote")).on_press(Msg::RemoveQuote));
        let mut column = widget::column::with_capacity(2)
            .spacing(spacing.space_xs)
            .push(bar);
        if self.show_quote {
            column = column.push(
                widget::scrollable(widget::text::caption(quote.text.as_str()))
                    .height(Length::Shrink),
            );
        }
        widget::container(column)
            .padding([spacing.space_xs, spacing.space_m])
            .width(Length::Fill)
            .max_height(260.0)
            .class(cosmic::theme::Container::Secondary)
            .into()
    }

    fn toolbar(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let tool = |name: &'static str, tip: String, format: Format| {
            widget::button::icon(icon::from_name(name))
                .tooltip(tip)
                .on_press(Msg::Format(format))
        };
        let text_tool = |label: &'static str, tip: String, format: Format| {
            widget::tooltip(
                widget::button::text(label).on_press(Msg::Format(format)),
                widget::text::body(tip),
                widget::tooltip::Position::Top,
            )
        };
        // A thin line between groups of tools. (The "light" divider is
        // trimmed by 8px at each end: at this height only a dot was left.)
        let sep = || -> Element<'_, Msg> {
            widget::divider::vertical::default()
                .height(Length::Fixed(20.0))
                .into()
        };
        // In a narrow pane the tools scroll sideways instead of running
        // off its edge; Preview stays in view at the end.
        let tools: Vec<Element<'_, Msg>> = vec![
            widget::dropdown(&self.paragraph_labels, Some(0), Msg::Paragraph)
                .width(Length::Fixed(130.0))
                .into(),
            sep(),
            tool("format-text-bold-symbolic", fl!("bold"), Format::Bold).into(),
            tool("format-text-italic-symbolic", fl!("italic"), Format::Italic).into(),
            tool(
                "format-text-underline-symbolic",
                fl!("underline"),
                Format::Underline,
            )
            .into(),
            tool(
                "format-text-strikethrough-symbolic",
                fl!("strikethrough"),
                Format::Strike,
            )
            .into(),
            text_tool("</>", fl!("code"), Format::Code).into(),
            sep(),
            // Bundled icons (see resources/icons/toolbar): COSMIC's theme
            // has no list icons, and a "•" text button is too small to see.
            bundled_tool(
                include_bytes!("../../resources/icons/toolbar/list-bullet-symbolic.svg"),
                fl!("bullet-list"),
                Format::Bullets,
            ),
            bundled_tool(
                include_bytes!("../../resources/icons/toolbar/list-ordered-symbolic.svg"),
                fl!("numbered-list"),
                Format::Numbers,
            ),
            tool("format-indent-more-symbolic", fl!("quote"), Format::Quote).into(),
            tool(
                "format-indent-less-symbolic",
                fl!("outdent"),
                Format::Outdent,
            )
            .into(),
            sep(),
            tool("insert-link-symbolic", fl!("insert-link"), Format::Link).into(),
            widget::button::icon(icon::from_name("face-smile-symbolic"))
                .tooltip(fl!("emoji"))
                .selected(self.show_emoji)
                .on_press(Msg::ToggleEmoji)
                .into(),
        ];
        let preview = widget::button::text(if self.preview.is_some() {
            fl!("edit")
        } else {
            fl!("preview")
        })
        .leading_icon(icon::from_name("document-print-preview-symbolic"))
        .on_press(Msg::TogglePreview);
        // Wraps onto a second line in a narrow pane (a horizontal scroller
        // drew its scrollbar over the buttons and hid the last ones).
        let tools = widget::flex_row(tools)
            .row_spacing(2)
            .column_spacing(2)
            .align_items(Alignment::Center);
        widget::row::with_capacity(2)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .padding([spacing.space_xxs, spacing.space_s])
            .push(widget::container(tools).width(Length::Fill))
            .push(preview)
            .into()
    }

    /// Send, send later, attach, security, save draft, when the draft was
    /// saved and discard. The buttons wrap onto more lines as the pane
    /// narrows, so none is cut off. The wrapping is measured here: a
    /// wrapping row was given more width than the pane showed and pushed
    /// buttons out of sight.
    fn footer(&self) -> Element<'_, Msg> {
        #[derive(Clone, Copy)]
        enum Item {
            Send,
            SendLater,
            Attach,
            Security,
            Save,
            Discard,
        }
        // Icon buttons are a 16px icon in 8px padding (with some room).
        const ICON: f32 = 36.0;
        let sending = self.sending;
        let send_later = self.send_later;
        let encrypt = self.encrypt;
        let secure = self.sign || self.encrypt || self.show_security;
        let saving = self.saving;
        let send_label = if sending { fl!("sending") } else { fl!("send") };
        let send_width = 56.0 + send_label.chars().count() as f32 * 9.0;
        let note = match (self.saved_at, self.dirty) {
            (Some(at), false) => fl!("draft-saved-at", time = at.format("%H:%M").to_string()),
            (Some(_), true) => fl!("draft-unsaved"),
            _ => String::new(),
        };
        let gap = cosmic::theme::spacing().space_xs;
        let build = move |item: Item| -> Element<'static, Msg> {
            match item {
                Item::Send if sending => widget::button::suggested(fl!("sending")).into(),
                Item::Send => widget::button::suggested(fl!("send"))
                    .leading_icon(icon::from_name("mail-send-symbolic"))
                    .on_press(Msg::Send)
                    .into(),
                Item::SendLater => {
                    widget::button::icon(icon::from_name("appointment-new-symbolic"))
                        .tooltip(fl!("send-later"))
                        .selected(send_later)
                        .on_press_maybe((!sending).then_some(Msg::ToggleSendLater))
                        .into()
                }
                Item::Attach => widget::button::icon(icon::from_name("mail-attachment-symbolic"))
                    .tooltip(fl!("attach-files"))
                    .on_press(Msg::Attach)
                    .into(),
                Item::Security => widget::button::icon(icon::from_name(if encrypt {
                    "security-high-symbolic"
                } else {
                    "security-medium-symbolic"
                }))
                .tooltip(fl!("sign-or-encrypt"))
                .selected(secure)
                .on_press(Msg::ToggleSecurity)
                .into(),
                // An icon like its neighbours: a labelled button got
                // squeezed into two cut-off lines in a narrow window.
                Item::Save => widget::button::icon(icon::from_name("document-save-symbolic"))
                    .tooltip(if saving {
                        fl!("saving")
                    } else {
                        fl!("save-draft")
                    })
                    .on_press_maybe((!saving).then_some(Msg::SaveDraft))
                    .into(),
                Item::Discard => widget::button::icon(icon::from_name("user-trash-symbolic"))
                    .tooltip(fl!("discard"))
                    .on_press(Msg::Discard)
                    .into(),
            }
        };
        cosmic::iced::widget::responsive(move |size| {
            // Fill lines from the left; a button that does not fit starts
            // the next line.
            let mut lines: Vec<Vec<Item>> = vec![Vec::new()];
            let mut used = 0.0;
            for item in [
                Item::Send,
                Item::SendLater,
                Item::Attach,
                Item::Security,
                Item::Save,
                Item::Discard,
            ] {
                let w = match item {
                    Item::Send => send_width,
                    _ => ICON,
                };
                let line = lines.last_mut().expect("a line");
                if line.is_empty() {
                    used = w;
                    line.push(item);
                } else if used + f32::from(gap) + w > size.width {
                    used = w;
                    lines.push(vec![item]);
                } else {
                    used += f32::from(gap) + w;
                    line.push(item);
                }
            }
            let mut column = widget::column::with_capacity(lines.len())
                .spacing(gap)
                .width(Length::Fill);
            for line in lines {
                let mut row = widget::row::with_capacity(line.len() + 1)
                    .spacing(gap)
                    .align_y(Alignment::Center)
                    .width(Length::Fill);
                for item in line {
                    // When the draft was saved, before the bin: cut off
                    // first when space is short.
                    if matches!(item, Item::Discard) {
                        row = row.push(
                            widget::container(
                                widget::text::caption(note.clone())
                                    .wrapping(cosmic::iced::widget::text::Wrapping::None),
                            )
                            .width(Length::Fill)
                            .align_x(cosmic::iced::alignment::Horizontal::Right)
                            .clip(true),
                        );
                    }
                    row = row.push(build(item));
                }
                column = column.push(row);
            }
            column.into()
        })
        .height(Length::Shrink)
        .into()
    }

    pub fn view(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let divider = || widget::divider::horizontal::light();

        let header = widget::row::with_capacity(3)
            .align_y(Alignment::Center)
            .padding([
                spacing.space_s,
                spacing.space_s,
                spacing.space_s,
                spacing.space_m,
            ])
            .push(widget::text::heading(self.title.clone()).width(Length::Fill))
            .push_maybe((!self.windowed).then(|| {
                widget::button::icon(icon::from_name("window-pop-out-symbolic"))
                    .tooltip(fl!("pop-out"))
                    .on_press(Msg::PopOut)
            }))
            .push(
                widget::button::icon(icon::from_name("window-close-symbolic"))
                    .tooltip(fl!("discard"))
                    .on_press(Msg::Discard),
            );

        let mut card = widget::column::with_capacity(12)
            .push(header)
            .push(divider());
        if self.sender_labels.len() > 1 {
            card = card
                .push(field_row(
                    fl!("from"),
                    widget::dropdown(&self.sender_labels, Some(self.sender), Msg::Account).into(),
                ))
                .push(divider());
        }
        let mut to_row = field_row(
            fl!("to"),
            self.address_field(AddressField::To, fl!("recipients"), Msg::To),
        );
        if !self.show_cc {
            to_row = to_row.push(widget::button::text(fl!("cc-bcc")).on_press(Msg::ShowCc));
        }
        card = card.push(to_row);
        if let Some(list) = self.suggestion_list(AddressField::To) {
            card = card.push(list);
        }
        card = card.push(divider());
        if self.show_cc {
            card = card
                .push(field_row(
                    fl!("cc"),
                    self.address_field(AddressField::Cc, String::new(), Msg::Cc),
                ))
                .push_maybe(self.suggestion_list(AddressField::Cc))
                .push(divider())
                .push(field_row(
                    fl!("bcc"),
                    self.address_field(AddressField::Bcc, String::new(), Msg::Bcc),
                ))
                .push_maybe(self.suggestion_list(AddressField::Bcc))
                .push(divider());
        }
        card = card
            .push(field_row(
                fl!("subject"),
                input(String::new(), &self.subject, Msg::Subject),
            ))
            .push(divider())
            .push(self.toolbar())
            .push(divider());
        if self.show_emoji {
            let mut grid = widget::row::with_capacity(EMOJI.len())
                .spacing(2)
                .padding([spacing.space_xxs, spacing.space_m]);
            for e in EMOJI {
                grid = grid.push(widget::button::text(*e).on_press(Msg::Emoji(e)));
            }
            card = card
                .push(widget::scrollable::horizontal(grid))
                .push(divider());
        }
        card = match &self.preview {
            Some(blocks) => card.push(
                widget::scrollable(
                    widget::container(super::document_view::view_with(blocks, |_| Msg::Ignore))
                        .padding(spacing.space_m)
                        .width(Length::Fill),
                )
                .height(Length::Fill),
            ),
            None => {
                let editor = spell_editor(
                    &self.body,
                    spacing.space_m,
                    |editor| {
                        editor
                            .on_action(Msg::Edit)
                            .key_binding(body_keys)
                            .placeholder(fl!("write-message"))
                            .class(cosmic::theme::iced::TextEditor::Custom(Box::new(
                                editor_style,
                            )))
                    },
                    self.correcting.is_some(),
                    Msg::Misspelled,
                );
                let mut editor = widget::popover(editor).on_close(Msg::CloseCorrections);
                if let Some(correcting) = &self.correcting {
                    editor = editor
                        .position(widget::popover::Position::Point(
                            correcting.misspelled.below,
                        ))
                        .popup(Self::corrections(correcting));
                }
                card.push(editor)
            }
        };
        if let Some(quote) = &self.quote {
            card = card.push(self.quote_view(quote));
        }
        if let Some(error) = &self.error {
            card = card.push(
                widget::container(widget::warning(error.as_str())).padding([0, spacing.space_m]),
            );
        }

        if self.asking.is_some() {
            let question = widget::flex_row(vec![
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .align_y(Alignment::Center)
                    .push(icon::from_name("mail-attachment-symbolic").size(16))
                    .push(widget::text::body(fl!("attachment-missing")))
                    .into(),
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(widget::button::suggested(fl!("attach-files")).on_press(Msg::Attach))
                    .push(widget::button::standard(fl!("send-anyway")).on_press(Msg::SendAnyway))
                    .into(),
            ])
            .row_spacing(spacing.space_xs)
            .column_spacing(spacing.space_m)
            .align_items(Alignment::Center)
            .justify_content(cosmic::widget::JustifyContent::SPACE_BETWEEN)
            .width(Length::Fill);
            card = card
                .push(divider())
                .push(widget::container(question).padding([spacing.space_xs, spacing.space_m]));
        }

        let footer = widget::container(self.footer()).padding([spacing.space_s, spacing.space_m]);
        if !self.attachments.is_empty() {
            let mut chips: Vec<Element<'_, Msg>> = Vec::new();
            for (i, file) in self.attachments.iter().enumerate() {
                chips.push(
                    widget::container(
                        widget::row::with_capacity(3)
                            .spacing(spacing.space_xxs)
                            .align_y(Alignment::Center)
                            .push(icon::from_name("mail-attachment-symbolic").size(14))
                            .push(widget::text::caption(format!(
                                "{} ({})",
                                file.name,
                                human_size(file.data.len())
                            )))
                            .push(
                                widget::button::icon(icon::from_name("window-close-symbolic"))
                                    .extra_small()
                                    .tooltip(fl!("remove"))
                                    .on_press(Msg::RemoveAttachment(i)),
                            ),
                    )
                    .padding([2, spacing.space_xs])
                    .class(cosmic::theme::Container::Secondary)
                    .into(),
                );
            }
            let chips = widget::flex_row(chips)
                .row_spacing(spacing.space_xxs)
                .column_spacing(spacing.space_xxs);
            card = card
                .push(divider())
                .push(widget::container(chips).padding([spacing.space_xs, spacing.space_m]));
        }
        if self.send_later {
            card = card.push(divider()).push(self.send_later_view());
        }
        if self.show_security {
            let selected = match self.scheme {
                mail_core::crypto::Scheme::Pgp => 0,
                mail_core::crypto::Scheme::Smime => 1,
            };
            card = card.push(divider()).push(
                widget::container(
                    widget::flex_row(vec![
                        widget::checkbox(self.sign)
                            .label(fl!("sign"))
                            .on_toggle(Msg::Sign)
                            .into(),
                        widget::checkbox(self.encrypt)
                            .label(fl!("encrypt"))
                            .on_toggle(Msg::Encrypt)
                            .into(),
                        widget::dropdown(&self.scheme_labels, Some(selected), Msg::Scheme).into(),
                        widget::button::text(fl!("import-key"))
                            .on_press(Msg::ImportKey)
                            .into(),
                    ])
                    .row_spacing(spacing.space_xxs)
                    .column_spacing(spacing.space_m)
                    // Checkboxes, the dropdown and the button on one line.
                    .align_items(Alignment::Center),
                )
                .padding([spacing.space_xs, spacing.space_m]),
            );
            if self.sign || self.encrypt {
                let note: Element<'_, Msg> = match &self.key_note {
                    Some((true, text)) => widget::warning(text.as_str()).into(),
                    Some((false, text)) => widget::text::caption(text.as_str()).into(),
                    None => widget::text::caption(fl!("keys-checking")).into(),
                };
                card = card.push(widget::container(note).padding(
                    cosmic::iced::Padding::from([0, spacing.space_m]).bottom(spacing.space_xs),
                ));
            }
        }
        card = card.push(divider()).push(footer);

        let content = widget::container(
            widget::container(card.height(Length::Fill))
                .class(cosmic::theme::Container::Card)
                .height(Length::Fill)
                .width(Length::Fill),
        )
        .padding(spacing.space_m)
        .height(Length::Fill);
        // Files dropped anywhere on the composer are attached.
        widget::dnd_destination(content, vec!["text/uri-list".into()])
            .on_finish(|_mime, data, _action, _x, _y| Msg::FilesDropped(data))
            .into()
    }
}

/// A Message-ID for a new draft, on the sender's domain.
fn new_draft_id(email: &str) -> String {
    let domain = email
        .rsplit_once('@')
        .map(|(_, d)| d)
        .unwrap_or("localhost");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}.{:x}.draft@{domain}", std::process::id())
}

fn human_size(bytes: usize) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backspace_in_an_empty_address_input_removes_the_last_recipient() {
        let address = |email: &str| mail_core::models::Address {
            name: None,
            email: email.into(),
        };
        let draft = compose::Draft {
            to: vec![address("ada@x.org"), address("bob@y.org")],
            ..Default::default()
        };
        let mut c = Composer::new(String::new(), &[], None, draft);
        // Not in an address input: nothing happens.
        c.update(Msg::Backspace);
        assert_eq!(split_addresses(&c.to).0.len(), 2);
        c.update(Msg::AddressFocus(AddressField::To, true));
        c.update(Msg::Backspace);
        assert_eq!(split_addresses(&c.to).0, ["ada@x.org"]);
        assert!(c.dirty);
        // Right after typing (the key deleted a letter): kept.
        c.update(Msg::To("b".into()));
        c.update(Msg::To(String::new()));
        c.update(Msg::Backspace);
        assert_eq!(split_addresses(&c.to).0, ["ada@x.org"]);
    }

    #[test]
    fn send_later_times() {
        use chrono::TimeZone;
        // Wednesday afternoon.
        let now = chrono::Local
            .with_ymd_and_hms(2026, 12, 2, 15, 0, 0)
            .unwrap();
        let choices = send_later_choices(now);
        let at = |i: usize| choices[i].1.format("%Y-%m-%d %H:%M").to_string();
        assert_eq!(at(0), "2026-12-02 16:00");
        assert_eq!(at(1), "2026-12-03 08:00");
        assert_eq!(at(2), "2026-12-07 08:00", "next Monday");
        let typed =
            |t: &str| parse_send_time(t, now).map(|d| d.format("%Y-%m-%d %H:%M").to_string());
        assert_eq!(
            typed("2026-12-24 09:30").as_deref(),
            Some("2026-12-24 09:30")
        );
        assert_eq!(typed("17:15").as_deref(), Some("2026-12-02 17:15"));
        assert_eq!(
            typed("09:00").as_deref(),
            Some("2026-12-03 09:00"),
            "past times are tomorrow"
        );
        assert_eq!(typed("2020-01-01 10:00"), None, "not in the past");
        assert_eq!(typed("soon"), None);
    }

    #[test]
    fn reply_bar_text_goes_before_the_signature() {
        let mut c = Composer::new(String::new(), &[], None, compose::Draft::default());
        c.body = Body::with_text("\n\n-- \nAda");
        c.begin_with("Sounds good!  ");
        assert_eq!(c.body.text(), "Sounds good!\n\n-- \nAda");
        assert!(c.dirty);
    }

    #[test]
    fn a_draft_from_a_removed_alias_waits_for_another_address() {
        let mut config = mail_core::config::guess_config("Ada", "ada@example.org");
        config.signature = "Ada".into();
        config.aliases = compose::parse_addresses("Shop <shop@alias.example>").unwrap();
        let accounts = [Account {
            id: 7,
            config,
            color: [0; 3],
        }];
        let saved = |sender: &str| {
            let draft = compose::Draft {
                to: compose::parse_addresses("bob@x.org").unwrap(),
                ..Default::default()
            };
            Composer::from_saved(&accounts, 7, draft, "1".into(), sender)
        };
        let from = |c: &Composer| c.outgoing().map(|(_, out)| out.from);
        assert_eq!(from(&saved("Ada@example.org")), Ok(None));
        assert_eq!(
            from(&saved("shop@alias.example")),
            Ok(Some("shop@alias.example".into()))
        );

        let mut c = saved("old@alias.example");
        assert!(c.outgoing().is_err());
        // Saving it again keeps the address, so it is asked about again.
        assert_eq!(
            c.draft().unwrap().1.from.as_deref(),
            Some("old@alias.example")
        );
        c.update(Msg::Account(1));
        assert_eq!(from(&c), Ok(Some("shop@alias.example".into())));
        c.update(Msg::Account(0));
        assert_eq!(from(&c), Ok(None));
    }

    #[test]
    fn a_missing_attachment_is_asked_about_once() {
        let mut c = Composer::new(String::new(), &[], None, compose::Draft::default());
        c.body = Body::with_text("The plan is attached.");
        assert!(c.asks_for_attachment(SendTime::Now));
        // Asked until it is answered.
        assert!(c.asks_for_attachment(SendTime::Now));
        assert_eq!(c.send_anyway(), Some(SendTime::Now));
        // Sent, undone and sent again.
        assert!(!c.asks_for_attachment(SendTime::Now));

        c.nothing_to_attach = false;
        assert!(c.asks_for_attachment(SendTime::Now));
        c.add_attachments(vec![mail_core::models::OutgoingAttachment {
            name: "plan.pdf".into(),
            mime_type: "application/pdf".into(),
            data: vec![1].into(),
        }]);
        assert_eq!(c.send_anyway(), None, "the question is gone");
        assert!(!c.asks_for_attachment(SendTime::Now));
    }

    #[test]
    fn address_fields_split_into_chips_and_typing() {
        let (done, typing) = split_addresses("ada@x.org, \"Doe, Jane\" <jane@y.org>; bo");
        assert_eq!(done, ["ada@x.org", "\"Doe, Jane\" <jane@y.org>"]);
        assert_eq!(typing, "bo");
        assert_eq!(
            join_addresses(&done, "bob@z.org"),
            "ada@x.org, \"Doe, Jane\" <jane@y.org>, bob@z.org"
        );
        assert_eq!(
            split_addresses("ada@x.org"),
            (vec![], "ada@x.org".to_owned())
        );
        assert_eq!(join_addresses(&[], ""), "");
    }

    #[test]
    fn a_recipient_dragged_to_another_field_moves_there() {
        let address = |name: &str, email: &str| mail_core::models::Address {
            name: Some(name.into()),
            email: email.into(),
        };
        let draft = compose::Draft {
            to: vec![address("Ada", "ada@x.org")],
            cc: vec![address("Bob", "bob@y.org"), address("Cy", "cy@z.org")],
            ..Default::default()
        };
        let mut c = Composer::new(String::new(), &[], None, draft);
        let bob = split_addresses(&c.cc).0[0].clone();
        let drag = RecipientDrag {
            field: AddressField::Cc,
            raw: bob.clone(),
            shown: bob.clone(),
        };
        let data = |mime: &str| {
            use cosmic::iced::clipboard::mime::AsMimeTypes;
            drag.as_bytes(mime).unwrap().into_owned()
        };
        c.update(Msg::AddressDropped(
            AddressField::To,
            RECIPIENT_MIME.into(),
            data(RECIPIENT_MIME),
        ));
        assert_eq!(split_addresses(&c.to).0, ["Ada <ada@x.org>", bob.as_str()]);
        assert_eq!(split_addresses(&c.cc).0.len(), 1, "it left Cc");
        assert!(c.dirty);
        // Dropped back on the field it is in: nothing changes.
        let to = c.to.clone();
        let drag = RecipientDrag {
            field: AddressField::To,
            raw: bob.clone(),
            shown: bob,
        };
        use cosmic::iced::clipboard::mime::AsMimeTypes;
        let same = drag.as_bytes(RECIPIENT_MIME).unwrap().into_owned();
        c.update(Msg::AddressDropped(
            AddressField::To,
            RECIPIENT_MIME.into(),
            same,
        ));
        assert_eq!(c.to, to);
    }

    #[test]
    fn addresses_dropped_as_text_are_added_once() {
        let mut c = Composer::new(String::new(), &[], None, compose::Draft::default());
        c.update(Msg::Cc("ad".into()));
        let text = b"Ada <ada@x.org>; bob@y.org\nnot an address".to_vec();
        c.update(Msg::AddressDropped(
            AddressField::Cc,
            "text/plain".into(),
            text.clone(),
        ));
        let (done, typing) = split_addresses(&c.cc);
        assert_eq!(done, ["Ada <ada@x.org>", "bob@y.org"]);
        assert_eq!(typing, "ad", "what was being typed stays");
        assert!(c.show_cc);
        // The field lit up while they were over it; dropping ends that.
        c.update(Msg::DropHover(Some(AddressField::Cc)));
        assert_eq!(c.drop_hover, Some(AddressField::Cc));
        c.update(Msg::DropHover(None));
        assert_eq!(c.drop_hover, None);
        c.update(Msg::DropHover(Some(AddressField::Cc)));
        // The same addresses again: not repeated.
        c.update(Msg::AddressDropped(
            AddressField::Cc,
            "text/plain".into(),
            text,
        ));
        assert_eq!(split_addresses(&c.cc).0.len(), 2);
        assert_eq!(c.drop_hover, None);
    }
}
