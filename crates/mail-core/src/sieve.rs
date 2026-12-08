// SPDX-License-Identifier: GPL-3.0-only

//! Server-side filters: the Sieve script (RFC 5228) Postnova keeps on the
//! mail server, and a small ManageSieve client (RFC 5804) to put it there
//! for IMAP accounts. JMAP accounts use JMAP Sieve (see `jmap.rs`).
//!
//! The script is Postnova's own, named [`SCRIPT_NAME`]. It is made active
//! only when no other script is: one the user wrote elsewhere is never
//! replaced, and Postnova's filters then stay on this computer.

use std::time::Duration;

use base64::Engine;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::config::{AccountConfig, Security, ServerConfig};
use crate::error::{Error, Result};
use crate::imap::Credential;

/// The name of Postnova's script on the server.
pub const SCRIPT_NAME: &str = "postnova";
/// ManageSieve's port.
pub const PORT: u16 = 4190;
const TIMEOUT: Duration = Duration::from_secs(10);

/// What became of the script on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// Saved and active: the server files the mail.
    Active,
    /// Saved, but another script is active, so it does nothing.
    Inactive,
}

/// The ManageSieve server of an account: its own setting, or the incoming
/// server's host on the standard port.
pub fn server(config: &AccountConfig) -> ServerConfig {
    config.sieve.clone().unwrap_or_else(|| ServerConfig {
        host: config.imap.host.clone(),
        port: PORT,
        // ManageSieve upgrades with STARTTLS on its one port.
        security: match config.imap.security {
            Security::None => Security::None,
            _ => Security::StartTls,
        },
    })
}

/// Postnova's script: mail from `blocked` senders (addresses, or
/// `@domain`) goes to the Junk folder, `junk`; with `special_use`, to
/// whichever folder the server marks as Junk (RFC 8579).
pub fn script(blocked: &[String], junk: &str, special_use: bool) -> String {
    let mut out = String::from(
        "# Written by Postnova: mail from senders blocked there goes to Junk.\n\
         # Postnova replaces this script whenever its blocked senders change.\n",
    );
    // A lone CR or LF is not allowed in a Sieve string, and the server
    // would refuse the whole script: control characters are dropped.
    let quote = |s: &str| {
        let clean: String = s.chars().filter(|c| !c.is_control()).collect();
        format!("\"{}\"", clean.replace('\\', "\\\\").replace('"', "\\\""))
    };
    let list = |items: &[&str]| {
        let quoted: Vec<String> = items.iter().map(|s| quote(s)).collect();
        format!("[{}]", quoted.join(", "))
    };
    let addresses: Vec<&str> = blocked
        .iter()
        .map(String::as_str)
        .filter(|p| !p.starts_with('@') && p.contains('@'))
        .collect();
    let domains: Vec<&str> = blocked
        .iter()
        .filter_map(|p| p.strip_prefix('@'))
        .filter(|d| !d.is_empty())
        .collect();
    if addresses.is_empty() && domains.is_empty() {
        return out;
    }
    let mut tests = Vec::new();
    if !addresses.is_empty() {
        tests.push(format!("address :is \"from\" {}", list(&addresses)));
    }
    if !domains.is_empty() {
        tests.push(format!("address :domain :is \"from\" {}", list(&domains)));
    }
    let (require, fileinto) = if special_use {
        (
            "require [\"fileinto\", \"special-use\"];",
            format!("fileinto :specialuse \"\\\\Junk\" {};", quote(junk)),
        )
    } else {
        (
            "require [\"fileinto\"];",
            format!("fileinto {};", quote(junk)),
        )
    };
    out.push_str(require);
    out.push('\n');
    out.push_str(&format!(
        "if anyof ({}) {{\n    {fileinto}\n    stop;\n}}\n",
        tests.join(", ")
    ));
    out
}

// ---- ManageSieve -----------------------------------------------------------

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

struct Client<S> {
    stream: BufReader<S>,
    capabilities: Vec<(String, String)>,
}

/// One response: the lines before the status, the status (`OK`, `NO` or
/// `BYE`) and its text.
struct Response {
    lines: Vec<String>,
    ok: bool,
    text: String,
}

impl<S: Stream> Client<S> {
    fn new(stream: S) -> Self {
        Self {
            stream: BufReader::new(stream),
            capabilities: Vec::new(),
        }
    }

    async fn read_line(&mut self) -> Result<String> {
        let mut line = String::new();
        if self.stream.read_line(&mut line).await? == 0 {
            return Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into()));
        }
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    async fn response(&mut self) -> Result<Response> {
        let mut lines = Vec::new();
        loop {
            let mut line = self.read_line().await?;
            // A literal ({n} or {n+}) continues on the next lines.
            while let Some(size) = literal_size(&line) {
                let mut data = vec![0; size];
                tokio::io::AsyncReadExt::read_exact(&mut self.stream, &mut data).await?;
                line.push_str(&String::from_utf8_lossy(&data));
                line.push_str(&self.read_line().await?);
            }
            let upper = line.to_ascii_uppercase();
            for status in ["OK", "NO", "BYE"] {
                if upper == status || upper.starts_with(&format!("{status} ")) {
                    return Ok(Response {
                        lines,
                        ok: status == "OK",
                        text: line[status.len()..].trim().to_owned(),
                    });
                }
            }
            lines.push(line);
        }
    }

    async fn command(&mut self, command: &str) -> Result<Response> {
        self.stream
            .get_mut()
            .write_all(format!("{command}\r\n").as_bytes())
            .await?;
        self.stream.get_mut().flush().await?;
        self.response().await
    }

    async fn ok(&mut self, command: &str) -> Result<Response> {
        let response = self.command(command).await?;
        if response.ok {
            Ok(response)
        } else {
            Err(Error::Message(format!("ManageSieve: {}", response.text)))
        }
    }

    fn read_capabilities(&mut self, response: &Response) {
        self.capabilities = response
            .lines
            .iter()
            .filter_map(|l| {
                let mut parts = quoted_strings(l).into_iter();
                Some((
                    parts.next()?.to_ascii_uppercase(),
                    parts.next().unwrap_or_default(),
                ))
            })
            .collect();
    }

    fn capability(&self, name: &str) -> Option<&str> {
        self.capabilities
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    async fn login(&mut self, username: &str, credential: &Credential) -> Result<()> {
        let mechanisms = self
            .capability("SASL")
            .unwrap_or_default()
            .to_ascii_uppercase();
        let b64 = |s: &[u8]| base64::engine::general_purpose::STANDARD.encode(s);
        let command = match credential {
            Credential::Password(password) => format!(
                "AUTHENTICATE \"PLAIN\" \"{}\"",
                b64(format!("\0{username}\0{password}").as_bytes())
            ),
            Credential::Token(token) if mechanisms.contains("XOAUTH2") => format!(
                "AUTHENTICATE \"XOAUTH2\" \"{}\"",
                crate::oauth::xoauth2(username, token)
            ),
            Credential::Token(token) => format!(
                "AUTHENTICATE \"OAUTHBEARER\" \"{}\"",
                b64(format!("n,a={username},\x01auth=Bearer {token}\x01\x01").as_bytes())
            ),
        };
        let response = self.command(&command).await?;
        if response.ok {
            Ok(())
        } else {
            Err(Error::Auth(response.text))
        }
    }

    /// Script names, and which one is active.
    async fn list(&mut self) -> Result<(Vec<String>, Option<String>)> {
        let response = self.ok("LISTSCRIPTS").await?;
        let mut names = Vec::new();
        let mut active = None;
        for line in &response.lines {
            let Some(name) = quoted_strings(line).into_iter().next() else {
                continue;
            };
            if line.to_ascii_uppercase().trim_end().ends_with("ACTIVE") {
                active = Some(name.clone());
            }
            names.push(name);
        }
        Ok((names, active))
    }

    async fn put(&mut self, name: &str, script: &str) -> Result<()> {
        let command = format!("PUTSCRIPT \"{name}\" {{{}+}}\r\n{script}", script.len());
        self.ok(&command).await.map(|_| ())
    }
}

/// Connects and reads the greeting, upgrading to TLS as `server` says.
async fn connect(server: &ServerConfig) -> Result<Client<Box<dyn Stream>>> {
    let tcp = TcpStream::connect((server.host.as_str(), server.port)).await?;
    let stream: Box<dyn Stream> = match server.security {
        Security::Tls => Box::new(crate::tls::connect(tcp, &server.host).await?),
        Security::None => Box::new(tcp),
        Security::StartTls => {
            let mut plain = Client::new(tcp);
            plain.response().await?;
            plain.ok("STARTTLS").await?;
            // Nothing more comes until the TLS handshake.
            let tcp = plain.stream.into_inner();
            Box::new(crate::tls::connect(tcp, &server.host).await?)
        }
    };
    let mut client = Client::new(stream);
    // The greeting (sent again after STARTTLS) lists the capabilities.
    let greeting = client.response().await?;
    client.read_capabilities(&greeting);
    Ok(client)
}

/// The size of a literal (`{12}` or `{12+}`) that ends a line.
fn literal_size(line: &str) -> Option<usize> {
    let inner = line.strip_suffix('}')?;
    let start = inner.rfind('{')?;
    inner[start + 1..].trim_end_matches('+').parse().ok()
}

/// The double-quoted strings of a line, unescaped.
fn quoted_strings(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut s = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => s.extend(chars.next()),
                '"' => break,
                c => s.push(c),
            }
        }
        out.push(s);
    }
    out
}

/// Puts Postnova's script on the account's ManageSieve server, and makes
/// it active when no other script is. `script_for` gets whether the server
/// knows the `special-use` extension.
pub async fn install(
    config: &AccountConfig,
    credential: &Credential,
    script_for: impl FnOnce(bool) -> String,
) -> Result<Installed> {
    let server = server(config);
    tokio::time::timeout(TIMEOUT, async {
        let mut client = connect(&server).await?;
        client.login(&config.username, credential).await?;
        let special_use = client
            .capability("SIEVE")
            .is_some_and(|s| s.split_whitespace().any(|e| e == "special-use"));
        client.put(SCRIPT_NAME, &script_for(special_use)).await?;
        let (_, active) = client.list().await?;
        let installed = match active.as_deref() {
            Some(SCRIPT_NAME) => Installed::Active,
            Some(_) => Installed::Inactive,
            None => {
                client.ok(&format!("SETACTIVE \"{SCRIPT_NAME}\"")).await?;
                Installed::Active
            }
        };
        let _ = client.command("LOGOUT").await;
        Ok(installed)
    })
    .await
    .map_err(|_| Error::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_for_blocked_senders() {
        let blocked = vec![
            "spam@example.com".to_owned(),
            "@junk.example".to_owned(),
            "odd\"name@x.org".to_owned(),
        ];
        assert_eq!(
            script(&blocked, "Junk Mail", true),
            "# Written by Postnova: mail from senders blocked there goes to Junk.\n\
             # Postnova replaces this script whenever its blocked senders change.\n\
             require [\"fileinto\", \"special-use\"];\n\
             if anyof (address :is \"from\" [\"spam@example.com\", \"odd\\\"name@x.org\"], \
             address :domain :is \"from\" [\"junk.example\"]) {\n    \
             fileinto :specialuse \"\\\\Junk\" \"Junk Mail\";\n    stop;\n}\n"
        );
        assert!(script(&blocked, "Junk", false).contains("fileinto \"Junk\";"));
        // Nothing blocked: comments only, which do nothing.
        assert!(
            script(&[], "Junk", true)
                .lines()
                .all(|l| l.starts_with('#'))
        );
    }

    #[test]
    fn line_breaks_in_a_blocked_sender_are_dropped() {
        let blocked = vec!["a\r\nb@x.org".to_owned(), "@bad\n.example".to_owned()];
        let s = script(&blocked, "Junk", true);
        assert!(s.contains("[\"ab@x.org\"]"), "{s}");
        assert!(s.contains("[\"bad.example\"]"), "{s}");
        assert!(!s.contains('\r'));
    }

    #[test]
    fn responses_are_read() {
        assert_eq!(literal_size("PUTSCRIPT \"a\" {12+}"), Some(12));
        assert_eq!(literal_size("{3}"), Some(3));
        assert_eq!(literal_size("\"name\""), None);
        assert_eq!(
            quoted_strings(r#""SIEVE" "fileinto \"x\"""#),
            ["SIEVE", "fileinto \"x\""]
        );
    }

    #[test]
    fn the_sieve_server_follows_the_incoming_one() {
        let mut config = crate::config::guess_config("Ada", "ada@example.org");
        let s = server(&config);
        assert_eq!((s.host.as_str(), s.port), ("imap.example.org", PORT));
        assert_eq!(s.security, Security::StartTls);
        config.sieve = Some(ServerConfig {
            host: "sieve.example.org".into(),
            port: 2000,
            security: Security::None,
        });
        assert_eq!(server(&config).port, 2000);
    }
}
