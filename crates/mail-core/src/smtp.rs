// SPDX-License-Identifier: GPL-3.0-only

//! Building and sending messages over SMTP.

use lettre::message::{Mailbox, MultiPart, header::ContentType};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::config::{AccountConfig, Security};
use crate::error::{Error, Result};
use crate::models::{Address, Outgoing};

/// Builds the RFC 5322 message for `out`, sent from `account`, signed
/// and/or encrypted when it asks to be (which runs GnuPG: call from a
/// blocking context then).
pub fn build(account: &AccountConfig, out: &Outgoing) -> Result<Message> {
    build_with(account, out, &crate::crypto::Gpg::default())
}

/// [`build`] with a given GnuPG (tests use their own keyring).
pub fn build_with(
    account: &AccountConfig,
    out: &Outgoing,
    gpg: &crate::crypto::Gpg,
) -> Result<Message> {
    // Signed, announced and identified as the address it goes out from, so
    // a message from an alias does not give the account's own away.
    let me = account.sender(out.from.as_deref()).ok_or_else(|| {
        Error::Message(format!(
            "{} is no longer one of this account's addresses",
            out.from.as_deref().unwrap_or_default()
        ))
    })?;
    let body = protect(content(out), out, &me.email, gpg)?;
    let mut builder = headers(&me, out)?.message_id(Some(new_message_id(&me.email)));
    // With a key of their own, the sender announces it (Autocrypt), so
    // replies can be encrypted without trading keys first.
    if let Some(key) = gpg.own_public_key(&me.email) {
        let value = crate::autocrypt::header_value(&me.email, &key);
        builder = builder.raw_header(
            lettre::message::header::HeaderValue::dangerous_new_pre_encoded(
                lettre::message::header::HeaderName::new_from_ascii_str("Autocrypt"),
                value.clone(),
                value,
            ),
        );
    }
    attach(builder, body)
}

/// A new, unique Message-ID under the sender's own domain. lettre adds
/// none by itself, and without one replies cannot be threaded with the
/// message (and not every server adds it). The machine's host name is
/// not used, so it is not given away.
fn new_message_id(email: &str) -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let domain = email
        .rsplit_once('@')
        .map(|(_, d)| d.trim())
        .filter(|d| !d.is_empty())
        .unwrap_or("localhost");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // RandomState is seeded randomly per process.
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(nanos);
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.write_u32(std::process::id());
    format!("<{nanos:x}.{:016x}@{domain}>", hasher.finish())
}

/// A message body: one part or several.
enum Body {
    Single(lettre::message::SinglePart),
    Multi(MultiPart),
}

impl Body {
    fn formatted(&self) -> Vec<u8> {
        match self {
            Self::Single(p) => p.formatted(),
            Self::Multi(p) => p.formatted(),
        }
    }
}

/// Adds a [`Body`] to a multipart (or starts one from its builder).
trait AddBody {
    fn add(self, body: Body) -> MultiPart;
}

impl AddBody for lettre::message::MultiPartBuilder {
    fn add(self, body: Body) -> MultiPart {
        match body {
            Body::Single(p) => self.singlepart(p),
            Body::Multi(p) => self.multipart(p),
        }
    }
}

impl AddBody for MultiPart {
    fn add(self, body: Body) -> MultiPart {
        match body {
            Body::Single(p) => self.singlepart(p),
            Body::Multi(p) => self.multipart(p),
        }
    }
}

fn attach(builder: lettre::message::MessageBuilder, body: Body) -> Result<Message> {
    match body {
        Body::Single(p) => builder.singlepart(p),
        Body::Multi(p) => builder.multipart(p),
    }
    .map_err(|e| Error::Message(e.to_string()))
}

/// Plain text, or plain text plus HTML when the message is formatted, and
/// the attachments after it.
fn content(out: &Outgoing) -> Body {
    use lettre::message::{Attachment, SinglePart};
    // An answer to an invitation: the text and its iCalendar form, which
    // calendar programs act on.
    if let Some(ics) = &out.calendar {
        // The method the object gives (REPLY, REQUEST, CANCEL).
        let method = ics
            .lines()
            .find_map(|l| l.strip_prefix("METHOD:"))
            .map(str::trim)
            .filter(|m| m.chars().all(|c| c.is_ascii_alphabetic()) && !m.is_empty())
            .unwrap_or("REPLY");
        let calendar = SinglePart::builder()
            .header(
                ContentType::parse(&format!("text/calendar; method={method}; charset=utf-8"))
                    .expect("valid MIME type"),
            )
            .body(ics.clone());
        return Body::Multi(
            MultiPart::alternative()
                .singlepart(SinglePart::plain(out.text.clone()))
                .singlepart(calendar),
        );
    }
    let text = || match &out.html {
        Some(html) => Body::Multi(MultiPart::alternative_plain_html(
            out.text.clone(),
            html.clone(),
        )),
        None => Body::Single(SinglePart::plain(out.text.clone())),
    };
    if out.attachments.is_empty() {
        return text();
    }
    let mut mixed = MultiPart::mixed().add(text());
    for file in &out.attachments {
        let content_type = ContentType::parse(&file.mime_type).unwrap_or_else(|_| {
            ContentType::parse("application/octet-stream").expect("valid MIME type")
        });
        mixed = mixed.singlepart(
            Attachment::new(file.name.clone()).body(file.data.as_ref().clone(), content_type),
        );
    }
    Body::Multi(mixed)
}

/// Signs and/or encrypts `body` as PGP/MIME (RFC 3156) or S/MIME (RFC
/// 8551) when `out` asks for it.
fn protect(body: Body, out: &Outgoing, me: &str, gpg: &crate::crypto::Gpg) -> Result<Body> {
    use crate::crypto::Scheme;
    use lettre::message::SinglePart;
    use lettre::message::header::{ContentDisposition, ContentTransferEncoding};
    if !out.sign && !out.encrypt {
        return Ok(body);
    }
    let scheme = out.scheme;
    // The signed text is the part as sent, without the line break that
    // belongs to the boundary after it.
    let signed_bytes = |body: &Body| {
        let mut bytes = body.formatted();
        if bytes.ends_with(b"\r\n") {
            bytes.truncate(bytes.len() - 2);
        }
        bytes
    };
    let typed = |t: &str| ContentType::parse(t).expect("valid MIME type");
    let recipients = || -> Result<Vec<String>> {
        let mut all: Vec<String> = out
            .to
            .iter()
            .chain(&out.cc)
            .chain(&out.bcc)
            .map(|a| a.email.clone())
            .collect();
        // The sender can read the sent copy.
        all.push(me.to_owned());
        all.sort_unstable_by_key(|e| e.to_lowercase());
        all.dedup_by_key(|e| e.to_lowercase());
        let missing = gpg.missing_keys(scheme, &all);
        if missing.is_empty() {
            Ok(all)
        } else {
            Err(Error::Message(format!(
                "no encryption key for {}",
                missing.join(", ")
            )))
        }
    };
    match (scheme, out.encrypt) {
        (Scheme::Pgp, false) => {
            let signature = gpg.sign(scheme, &signed_bytes(&body), me)?;
            Ok(Body::Multi(
                MultiPart::signed("application/pgp-signature".into(), "pgp-sha256".into())
                    .add(body)
                    .singlepart(
                        SinglePart::builder()
                            .header(typed("application/pgp-signature; name=\"signature.asc\""))
                            .header(ContentDisposition::attachment("signature.asc"))
                            .body(String::from_utf8_lossy(&signature).into_owned()),
                    ),
            ))
        }
        (Scheme::Pgp, true) => {
            let recipients = recipients()?;
            let sealed = gpg.encrypt(
                scheme,
                &body.formatted(),
                &recipients,
                out.sign.then_some(me),
            )?;
            Ok(Body::Multi(
                MultiPart::encrypted("application/pgp-encrypted".into())
                    .singlepart(
                        SinglePart::builder()
                            .header(typed("application/pgp-encrypted"))
                            .body(String::from("Version: 1\r\n")),
                    )
                    .singlepart(
                        SinglePart::builder()
                            .header(typed("application/octet-stream; name=\"encrypted.asc\""))
                            .header(ContentDisposition::inline_with_name("encrypted.asc"))
                            .body(String::from_utf8_lossy(&sealed).into_owned()),
                    ),
            ))
        }
        (Scheme::Smime, encrypt) => {
            let body = if out.sign {
                let signature = gpg.sign(scheme, &signed_bytes(&body), me)?;
                Body::Multi(
                    MultiPart::signed("application/pkcs7-signature".into(), "sha-256".into())
                        .add(body)
                        .singlepart(
                            SinglePart::builder()
                                .header(typed("application/pkcs7-signature; name=\"smime.p7s\""))
                                .header(ContentTransferEncoding::Base64)
                                .header(ContentDisposition::attachment("smime.p7s"))
                                .body(signature),
                        ),
                )
            } else {
                body
            };
            if !encrypt {
                return Ok(body);
            }
            let recipients = recipients()?;
            let sealed = gpg.encrypt(scheme, &body.formatted(), &recipients, None)?;
            Ok(Body::Single(
                SinglePart::builder()
                    .header(typed(
                        "application/pkcs7-mime; smime-type=enveloped-data; name=\"smime.p7m\"",
                    ))
                    .header(ContentTransferEncoding::Base64)
                    .header(ContentDisposition::attachment("smime.p7m"))
                    .body(sealed),
            ))
        }
    }
}

/// A draft: like [`build`], but recipients are optional and the
/// Message-ID is `draft_id`, so a later save can find and replace it.
pub fn build_draft(account: &AccountConfig, out: &Outgoing, draft_id: &str) -> Result<Message> {
    // Drafts are kept as written, so one marked to be encrypted would put
    // its text on the server in the clear.
    if out.encrypt {
        return Err(Error::Message(
            "an email to be encrypted is not saved as a draft".into(),
        ));
    }
    let me: lettre::Address = account
        .email
        .parse()
        .map_err(|e| Error::Message(format!("{}: {e}", account.email)))?;
    let envelope = lettre::address::Envelope::new(Some(me.clone()), vec![me])
        .map_err(|e| Error::Message(e.to_string()))?;
    // A draft keeps the address it was written from, even one removed since:
    // it is asked about when the draft is opened again.
    let sender = account
        .sender(out.from.as_deref())
        .unwrap_or_else(|| Address {
            name: Some(account.name.clone()),
            email: out.from.clone().unwrap_or_default(),
        });
    let builder = headers(&sender, out)?
        .message_id(Some(format!(
            "<{}>",
            draft_id.trim().trim_matches(['<', '>'])
        )))
        .envelope(envelope);
    // Drafts are kept as written, not signed.
    attach(builder, content(out))
}

fn headers(sender: &Address, out: &Outgoing) -> Result<lettre::message::MessageBuilder> {
    let mut builder = Message::builder()
        .from(mailbox(sender)?)
        .subject(&out.subject);
    for a in &out.to {
        builder = builder.to(mailbox(a)?);
    }
    for a in &out.cc {
        builder = builder.cc(mailbox(a)?);
    }
    for a in &out.bcc {
        builder = builder.bcc(mailbox(a)?);
    }
    let bracket = |id: &str| format!("<{}>", id.trim().trim_matches(['<', '>']));
    if let Some(id) = &out.in_reply_to {
        builder = builder.in_reply_to(bracket(id));
    }
    let mut chain: Vec<String> = out.references.iter().map(|r| bracket(r)).collect();
    if let Some(id) = &out.in_reply_to
        && !chain.contains(&bracket(id))
    {
        chain.push(bracket(id));
    }
    if !chain.is_empty() {
        builder = builder.references(chain.join(" "));
    }
    Ok(builder)
}

pub async fn send(
    account: &AccountConfig,
    credential: &crate::imap::Credential,
    message: &Message,
) -> Result<()> {
    let server = &account.smtp;
    // A bridge on this computer (Proton Mail Bridge) has a certificate of
    // its own making; see `tls::is_loopback`.
    let tls = |host: &str| {
        let local = crate::tls::is_loopback(host);
        TlsParameters::builder(host.to_owned())
            .dangerous_accept_invalid_certs(local)
            .dangerous_accept_invalid_hostnames(local)
            .build()
    };
    let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&server.host)
        .port(server.port)
        .tls(match server.security {
            Security::Tls => Tls::Wrapper(tls(&server.host)?),
            Security::StartTls => Tls::Required(tls(&server.host)?),
            Security::None => Tls::None,
        })
        .credentials(Credentials::new(
            account.username.clone(),
            match credential {
                crate::imap::Credential::Password(p) | crate::imap::Credential::Token(p) => {
                    p.clone()
                }
            },
        ))
        .authentication(match credential {
            crate::imap::Credential::Password(_) => vec![Mechanism::Plain, Mechanism::Login],
            crate::imap::Credential::Token(_) => vec![Mechanism::Xoauth2],
        })
        .timeout(Some(std::time::Duration::from_secs(60)))
        .build();
    tracing::debug!(host = server.host, port = server.port, security = ?server.security, "SMTP sending");
    match transport.send(message.clone()).await {
        Ok(response) => {
            tracing::info!(host = server.host, code = %response.code(), "SMTP accepted message");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(host = server.host, "SMTP send failed: {e}");
            Err(e.into())
        }
    }
}

fn mailbox(a: &Address) -> Result<Mailbox> {
    let email = a
        .email
        .parse()
        .map_err(|e| Error::Message(format!("{}: {e}", a.email)))?;
    Ok(Mailbox::new(
        a.name.clone().filter(|n| !n.is_empty()),
        email,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::guess_config;

    /// A fake SMTP server on a free port for one connection: it takes the
    /// whole message, then answers `final_reply`, or hangs up without an
    /// answer when there is none.
    async fn fake_server(final_reply: Option<&'static str>) -> u16 {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            write.write_all(b"220 fake ESMTP\r\n").await.unwrap();
            let mut in_data = false;
            while let Ok(Some(line)) = lines.next_line().await {
                if in_data {
                    if line == "." {
                        in_data = false;
                        match final_reply {
                            Some(reply) => write.write_all(reply.as_bytes()).await.unwrap(),
                            None => return, // hang up without a reply
                        }
                    }
                    continue;
                }
                let upper = line.to_ascii_uppercase();
                let reply: &[u8] = if upper.starts_with("EHLO") {
                    b"250-fake\r\n250 AUTH PLAIN\r\n"
                } else if upper.starts_with("AUTH") {
                    b"235 ok\r\n"
                } else if upper.starts_with("DATA") {
                    in_data = true;
                    b"354 go on\r\n"
                } else if upper.starts_with("QUIT") {
                    let _ = write.write_all(b"221 bye\r\n").await;
                    return;
                } else {
                    b"250 ok\r\n"
                };
                write.write_all(reply).await.unwrap();
            }
        });
        port
    }

    fn fake_account(port: u16) -> (AccountConfig, Message, crate::imap::Credential) {
        let mut account = guess_config("Me", "me@example.org");
        account.smtp = crate::config::ServerConfig {
            host: "127.0.0.1".into(),
            port,
            security: Security::None,
        };
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "you@example.org".into(),
            }],
            subject: "Hi".into(),
            text: "Hello".into(),
            ..Default::default()
        };
        let message = build(&account, &out).unwrap();
        (
            account,
            message,
            crate::imap::Credential::Password("secret".into()),
        )
    }

    /// Each way a send can end is told apart: whether it may be sent again
    /// by itself, and whether it may have gone out despite the failure.
    #[tokio::test]
    async fn send_outcomes_are_told_apart() {
        // Accepted.
        let (account, message, credential) =
            fake_account(fake_server(Some("250 queued\r\n")).await);
        send(&account, &credential, &message).await.unwrap();

        // Refused for now (mailbox busy): certainly not delivered, try later.
        let (account, message, credential) =
            fake_account(fake_server(Some("451 try again later\r\n")).await);
        let err = send(&account, &credential, &message).await.unwrap_err();
        assert!(err.is_retryable(), "{err}");
        assert!(!err.may_have_been_sent(), "{err}");

        // Refused for good (no such mailbox): neither tried again nor
        // thought to have gone out.
        let (account, message, credential) =
            fake_account(fake_server(Some("550 no such user\r\n")).await);
        let err = send(&account, &credential, &message).await.unwrap_err();
        assert!(!err.is_retryable(), "{err}");
        assert!(!err.may_have_been_sent(), "{err}");
    }

    /// A server that takes the whole message, then hangs up instead of
    /// answering: the message may have been delivered, so it must not be
    /// sent again by itself.
    #[tokio::test]
    async fn a_send_cut_off_after_the_data_is_not_retried() {
        let (mut account, message, credential) = fake_account(fake_server(None).await);
        let err = send(&account, &credential, &message).await.unwrap_err();
        assert!(!err.is_retryable(), "{err}");
        assert!(err.may_have_been_sent(), "{err}");

        // Nobody listening: certainly not sent, so it is retried later.
        // Port 1 is privileged, so no other test can be listening there
        // (a freed random port could be taken by one running alongside).
        account.smtp.port = 1;
        let err = send(&account, &credential, &message).await.unwrap_err();
        assert!(err.is_retryable(), "{err}");
        assert!(!err.may_have_been_sent(), "{err}");
    }

    #[test]
    fn a_message_from_an_alias_names_only_the_alias() {
        let mut account = guess_config("Ada", "ada@example.org");
        account.aliases = vec![
            Address {
                name: None,
                email: "shop@alias.example".into(),
            },
            Address {
                name: Some("Support".into()),
                email: "help@alias.example".into(),
            },
        ];
        let mut out = Outgoing {
            from: Some("Shop@alias.example".into()),
            to: vec![Address {
                name: None,
                email: "you@example.com".into(),
            }],
            ..Default::default()
        };
        let sent = |out: &Outgoing| {
            let message = build(&account, out).unwrap();
            let sender = message.envelope().from().unwrap().to_string();
            (sender, String::from_utf8(message.formatted()).unwrap())
        };
        let (sender, raw) = sent(&out);
        assert_eq!(sender, "shop@alias.example");
        assert!(raw.contains("From: Ada <shop@alias.example>"), "{raw}");
        assert!(!raw.contains("example.org"), "{raw}");
        out.from = Some("help@alias.example".into());
        assert!(sent(&out).1.contains("From: Support <help@alias.example>"));
        out.from = None;
        assert!(sent(&out).1.contains("From: Ada <ada@example.org>"));

        // Removed since: refused, not sent from another address. Its draft
        // still says where it was to come from.
        out.from = Some("old@alias.example".into());
        assert!(build(&account, &out).is_err());
        let draft = build_draft(&account, &out, "1.draft@example.org").unwrap();
        let raw = String::from_utf8(draft.formatted()).unwrap();
        assert!(raw.contains("From: Ada <old@alias.example>"), "{raw}");
    }

    #[test]
    fn invitation_answers_carry_the_calendar_part() {
        let account = crate::config::guess_config("Bob", "bob@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            subject: "Accepted: Design review".into(),
            text: "Bob has accepted.".into(),
            calendar: Some("BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nEND:VCALENDAR\r\n".into()),
            ..Default::default()
        };
        let raw = String::from_utf8(build(&account, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("multipart/alternative"));
        assert!(raw.contains("text/calendar; method=REPLY"));
        assert!(raw.contains("METHOD:REPLY"));
    }

    #[test]
    fn sent_mail_gets_a_unique_message_id() {
        let account = crate::config::guess_config("Me", "me@example.org");
        let out = Outgoing {
            subject: "hi".into(),
            to: vec![Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            ..Default::default()
        };
        let id = |m: &Message| {
            let raw = String::from_utf8(m.formatted()).unwrap();
            raw.lines()
                .find_map(|l| l.strip_prefix("Message-ID: ").map(str::to_owned))
                .unwrap()
        };
        let (a, b) = (
            build(&account, &out).unwrap(),
            build(&account, &out).unwrap(),
        );
        assert!(id(&a).ends_with("@example.org>"), "{}", id(&a));
        assert_ne!(id(&a), id(&b));
    }

    #[test]
    fn builds_reply_with_headers() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: Some("Ada".into()),
                email: "ada@example.org".into(),
            }],
            subject: "Re: notes".into(),
            text: "Thanks!".into(),
            in_reply_to: Some("abc@example.org".into()),
            references: vec!["root@example.org".into()],
            ..Default::default()
        };
        let raw = String::from_utf8(build(&account, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("From: Me <me@example.org>"));
        assert!(raw.contains("To: Ada <ada@example.org>"));
        assert!(raw.contains("In-Reply-To: <abc@example.org>"));
        assert!(raw.contains("References: <root@example.org> <abc@example.org>"));
        assert!(raw.contains("Thanks!"));
    }

    #[test]
    fn drafts_need_no_recipients_and_keep_their_id() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            subject: "Unfinished".into(),
            text: "Half a thought".into(),
            ..Default::default()
        };
        assert!(
            build(&account, &out).is_err(),
            "a real message needs a recipient"
        );
        let raw = String::from_utf8(
            build_draft(&account, &out, "d1@example.org")
                .unwrap()
                .formatted(),
        )
        .unwrap();
        assert!(raw.contains("Message-ID: <d1@example.org>"));
        assert!(raw.contains("Half a thought"));
    }

    #[test]
    fn emails_to_be_encrypted_are_never_saved_as_drafts() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            subject: "Secret".into(),
            text: "For your eyes only".into(),
            encrypt: true,
            ..Default::default()
        };
        assert!(build_draft(&account, &out, "d2@example.org").is_err());
    }

    #[test]
    fn formatted_messages_carry_html_and_plain_text() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            text: "**hi**".into(),
            html: Some("<p><strong>hi</strong></p>".into()),
            ..Default::default()
        };
        let raw = String::from_utf8(build(&account, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("multipart/alternative"));
        assert!(raw.contains("text/plain") && raw.contains("text/html"));
        assert!(raw.contains("<strong>hi</strong>"));
    }

    #[test]
    fn attachments_go_out_as_mixed_parts() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            text: "See attached".into(),
            attachments: vec![crate::models::OutgoingAttachment {
                name: "report.pdf".into(),
                mime_type: "application/pdf".into(),
                data: std::sync::Arc::new(b"%PDF-1.4 test".to_vec()),
            }],
            ..Default::default()
        };
        let raw = String::from_utf8(build(&account, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("multipart/mixed"));
        assert!(raw.contains("application/pdf"));
        assert!(raw.contains("report.pdf"));
        // The parser sees it as an attachment again.
        let parsed = crate::parse::body(1, raw.as_bytes());
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(parsed.attachments[0].name, "report.pdf");
        let (name, mime, data) = crate::parse::attachment(raw.as_bytes(), 0).unwrap();
        assert_eq!(
            (name.as_str(), mime.as_str(), data.as_slice()),
            ("report.pdf", "application/pdf", &b"%PDF-1.4 test"[..])
        );
        assert!(parsed.text.contains("See attached"));
        assert_eq!(
            crate::models::guess_mime("Q3.XLSX"),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        );
    }

    #[test]
    fn rejects_bad_address() {
        let account = guess_config("Me", "me@example.org");
        let out = Outgoing {
            to: vec![Address {
                name: None,
                email: "not an address".into(),
            }],
            ..Default::default()
        };
        assert!(build(&account, &out).is_err());
    }
}
