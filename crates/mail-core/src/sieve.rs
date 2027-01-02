// SPDX-License-Identifier: GPL-3.0-only

//! Server-side filters: the Sieve script (RFC 5228) Postnova keeps on the
//! mail server, and a small ManageSieve client (RFC 5804) to put it there.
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
use crate::models::RuleField;

/// The name of Postnova's script on the server.
pub const SCRIPT_NAME: &str = "postnova";
/// ManageSieve's port.
pub const PORT: u16 = 4190;
const TIMEOUT: Duration = Duration::from_secs(10);
/// The largest literal read from a server: capability lists and script
/// names are small, and a larger size would only be a broken or hostile
/// server asking for the memory.
const MAX_LITERAL: usize = 1 << 20;

/// What became of the script on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// Saved and active: the server files the mail.
    Active,
    /// Saved and active, but the server cannot do all of it (set flags).
    Partial,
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

/// The Sieve extensions of a server that Postnova's script uses.
#[derive(Debug, Clone, Copy, Default)]
pub struct Extensions {
    /// Folders by their use, such as Junk (RFC 8579).
    pub special_use: bool,
    /// Marking mail read or starred (RFC 5232).
    pub flags: bool,
}

/// A rule as the script needs it: its folder by name.
#[derive(Debug, Clone)]
pub struct ScriptRule {
    pub field: RuleField,
    pub text: String,
    /// The folder's path, in UTF-8.
    pub folder: Option<String>,
    pub mark_read: bool,
    pub star: bool,
}

/// Postnova's script: mail from `blocked` senders (addresses, or
/// `@domain`) goes to the Junk folder, `junk`; with `special_use`, to
/// whichever folder the server marks as Junk. Other mail goes through the
/// `rules`, the first that fits.
pub fn script(
    blocked: &[String],
    rules: &[ScriptRule],
    junk: &str,
    Extensions { special_use, flags }: Extensions,
) -> String {
    let mut out = String::from(
        "# Written by Postnova: its blocked senders and its rules for new mail.\n\
         # Postnova replaces this script whenever they change.\n",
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
    let blocks = !(addresses.is_empty() && domains.is_empty());
    if !blocks && rules.is_empty() {
        return out;
    }
    let mut tests = Vec::new();
    if !addresses.is_empty() {
        tests.push(format!("address :is \"from\" {}", list(&addresses)));
    }
    if !domains.is_empty() {
        tests.push(format!("address :domain :is \"from\" {}", list(&domains)));
    }
    let mut require = vec!["fileinto"];
    if blocks && special_use {
        require.push("special-use");
    }
    if flags && rules.iter().any(|r| r.mark_read || r.star) {
        require.push("imap4flags");
    }
    out.push_str(&format!("require {};\n", list(&require)));
    if blocks {
        let fileinto = if special_use {
            format!("fileinto :specialuse \"\\\\Junk\" {};", quote(junk))
        } else {
            format!("fileinto {};", quote(junk))
        };
        out.push_str(&format!(
            "if anyof ({}) {{\n    {fileinto}\n    stop;\n}}\n",
            tests.join(", ")
        ));
    }
    for rule in rules {
        let header = match rule.field {
            RuleField::From => "\"from\"",
            RuleField::To => "[\"to\", \"cc\"]",
            RuleField::Subject => "\"subject\"",
        };
        out.push_str(&format!(
            "if header :contains {header} {} {{\n",
            quote(&rule.text)
        ));
        if flags && rule.mark_read {
            out.push_str("    addflag \"\\\\Seen\";\n");
        }
        if flags && rule.star {
            out.push_str("    addflag \"\\\\Flagged\";\n");
        }
        if let Some(folder) = &rule.folder {
            out.push_str(&format!("    fileinto {};\n", quote(folder)));
        }
        out.push_str("    stop;\n}\n");
    }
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
                if size > MAX_LITERAL {
                    return Err(Error::Message(format!(
                        "ManageSieve: the server sent a literal of {size} bytes"
                    )));
                }
                let mut data = vec![0; size];
                tokio::io::AsyncReadExt::read_exact(&mut self.stream, &mut data).await?;
                // In place of `{n}`, as the quoted string it stands for.
                if let Some(cut) = line.rfind('{') {
                    line.truncate(cut);
                }
                line.push('"');
                for c in String::from_utf8_lossy(&data).chars() {
                    if matches!(c, '"' | '\\') {
                        line.push('\\');
                    }
                    line.push(c);
                }
                line.push('"');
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
/// it active when no other script is. `script_for` gets what the server
/// knows.
pub async fn install(
    config: &AccountConfig,
    credential: &Credential,
    script_for: impl FnOnce(Extensions) -> String,
) -> Result<Installed> {
    let server = server(config);
    tokio::time::timeout(TIMEOUT, async {
        let mut client = connect(&server).await?;
        put_script(&mut client, &config.username, credential, script_for).await
    })
    .await
    .map_err(|_| Error::Timeout)?
}

/// Logs in, saves the script, and makes it active when no other is.
async fn put_script<S: Stream>(
    client: &mut Client<S>,
    username: &str,
    credential: &Credential,
    script_for: impl FnOnce(Extensions) -> String,
) -> Result<Installed> {
    client.login(username, credential).await?;
    let extensions = {
        let listed = client.capability("SIEVE").unwrap_or_default();
        let knows = |extension| listed.split_whitespace().any(|e| e == extension);
        Extensions {
            special_use: knows("special-use"),
            flags: knows("imap4flags"),
        }
    };
    client.put(SCRIPT_NAME, &script_for(extensions)).await?;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ManageSieve server playing `replies` in turn: the greeting, then
    /// one reply per command. It records the commands, a script's literal
    /// read with its command.
    fn fake_server(
        replies: &'static [&'static str],
    ) -> (
        Client<tokio::io::DuplexStream>,
        tokio::task::JoinHandle<Vec<String>>,
    ) {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(theirs);
            let mut read = BufReader::new(read);
            let mut commands = Vec::new();
            let mut replies = replies.iter();
            write
                .write_all(replies.next().unwrap().as_bytes())
                .await
                .unwrap();
            loop {
                let mut line = String::new();
                if read.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let mut line = line.trim_end().to_owned();
                if let Some(size) = literal_size(&line) {
                    let mut data = vec![0; size + 2];
                    tokio::io::AsyncReadExt::read_exact(&mut read, &mut data)
                        .await
                        .unwrap();
                    line.push('\n');
                    line.push_str(String::from_utf8_lossy(&data[..size]).as_ref());
                }
                commands.push(line);
                let Some(reply) = replies.next() else { break };
                write.write_all(reply.as_bytes()).await.unwrap();
            }
            commands
        });
        (Client::new(ours), task)
    }

    const GREETING: &str = "\"IMPLEMENTATION\" \"Test\"\r\n\"SASL\" \"PLAIN XOAUTH2\"\r\n\
                            \"SIEVE\" \"fileinto special-use\"\r\nOK \"Ready\"\r\n";

    async fn install_with(
        replies: &'static [&'static str],
        credential: Credential,
    ) -> (Result<Installed>, Vec<String>) {
        let (mut client, task) = fake_server(replies);
        let greeting = client.response().await.unwrap();
        client.read_capabilities(&greeting);
        let result = put_script(&mut client, "me@example.org", &credential, |known| {
            format!("# special-use: {}\n", known.special_use)
        })
        .await;
        drop(client);
        (result, task.await.unwrap())
    }

    #[tokio::test]
    async fn installs_and_activates_the_script() {
        let (result, commands) = install_with(
            &[
                GREETING,
                "OK\r\n",
                "OK \"Saved\"\r\n",
                "\"other\"\r\nOK\r\n",
                "OK\r\n",
                "OK \"Bye\"\r\n",
            ],
            Credential::Password("secret".into()),
        )
        .await;
        assert_eq!(result.unwrap(), Installed::Active);
        // PLAIN: "\0user\0password", in base64.
        assert_eq!(
            commands[0],
            "AUTHENTICATE \"PLAIN\" \"AG1lQGV4YW1wbGUub3JnAHNlY3JldA==\""
        );
        assert_eq!(
            commands[1],
            "PUTSCRIPT \"postnova\" {20+}\n# special-use: true\n"
        );
        assert_eq!(commands[2], "LISTSCRIPTS");
        assert_eq!(commands[3], "SETACTIVE \"postnova\"");
        assert_eq!(commands[4], "LOGOUT");
    }

    #[tokio::test]
    async fn another_active_script_is_left_active() {
        let (result, commands) = install_with(
            &[
                GREETING,
                "OK\r\n",
                "OK\r\n",
                "\"postnova\"\r\n\"vacation\" ACTIVE\r\nOK\r\n",
                "OK\r\n",
            ],
            Credential::Token("tok".into()),
        )
        .await;
        assert_eq!(result.unwrap(), Installed::Inactive);
        // The server offers XOAUTH2, so a token uses it.
        assert!(
            commands[0].starts_with("AUTHENTICATE \"XOAUTH2\" "),
            "{}",
            commands[0]
        );
        assert!(!commands.iter().any(|c| c.starts_with("SETACTIVE")));
    }

    #[tokio::test]
    async fn our_script_already_active_stays_so() {
        let (result, _) = install_with(
            &[
                GREETING,
                "OK\r\n",
                "OK\r\n",
                "\"postnova\" ACTIVE\r\nOK\r\n",
                "OK\r\n",
            ],
            Credential::Password("p".into()),
        )
        .await;
        assert_eq!(result.unwrap(), Installed::Active);
    }

    #[tokio::test]
    async fn a_refused_login_is_an_authentication_error() {
        let (result, _) = install_with(
            &[GREETING, "NO \"Wrong password\"\r\n"],
            Credential::Password("p".into()),
        )
        .await;
        assert!(matches!(result, Err(Error::Auth(text)) if text == "\"Wrong password\""));
    }

    #[tokio::test]
    async fn a_refused_script_says_why() {
        let (result, _) = install_with(
            &[GREETING, "OK\r\n", "NO {13}\r\nsyntax error\n\r\n"],
            Credential::Password("p".into()),
        )
        .await;
        let Err(Error::Message(text)) = result else {
            panic!("{result:?}")
        };
        assert!(text.contains("syntax error"), "{text}");
    }

    #[tokio::test]
    async fn literals_continue_a_line_and_huge_ones_are_refused() {
        let (mut client, _task) = fake_server(&["\"SIEVE\" {9}\r\nfileinto \r\nOK\r\n"]);
        let greeting = client.response().await.unwrap();
        client.read_capabilities(&greeting);
        assert_eq!(client.capability("SIEVE"), Some("fileinto "));

        let (mut client, _task) = fake_server(&["\"SIEVE\" {99999999999}\r\n"]);
        assert!(client.response().await.is_err());
    }

    #[test]
    fn literal_sizes_and_quoted_strings() {
        assert_eq!(literal_size("PUTSCRIPT \"a\" {12+}"), Some(12));
        assert_eq!(literal_size("\"x\" {3}"), Some(3));
        assert_eq!(literal_size("no literal"), None);
        assert_eq!(literal_size("{x}"), None);
        assert_eq!(
            quoted_strings(r#""SASL" "PLAIN" "a\"b" "unterminated"#),
            ["SASL", "PLAIN", "a\"b", "unterminated"]
        );
    }

    #[test]
    fn script_for_blocked_senders() {
        let blocked = vec![
            "spam@example.com".to_owned(),
            "@junk.example".to_owned(),
            "odd\"name@x.org".to_owned(),
        ];
        let special_use = Extensions {
            special_use: true,
            flags: false,
        };
        assert_eq!(
            script(&blocked, &[], "Junk Mail", special_use),
            "# Written by Postnova: its blocked senders and its rules for new mail.\n\
             # Postnova replaces this script whenever they change.\n\
             require [\"fileinto\", \"special-use\"];\n\
             if anyof (address :is \"from\" [\"spam@example.com\", \"odd\\\"name@x.org\"], \
             address :domain :is \"from\" [\"junk.example\"]) {\n    \
             fileinto :specialuse \"\\\\Junk\" \"Junk Mail\";\n    stop;\n}\n"
        );
        assert!(
            script(&blocked, &[], "Junk", Extensions::default()).contains("fileinto \"Junk\";")
        );
        // Nothing blocked: comments only, which do nothing.
        assert!(
            script(&[], &[], "Junk", special_use)
                .lines()
                .all(|l| l.starts_with('#'))
        );
    }

    #[test]
    fn rules_follow_the_blocked_senders() {
        let rule = |field, text: &str| ScriptRule {
            field,
            text: text.into(),
            folder: None,
            mark_read: false,
            star: false,
        };
        let rules = [
            ScriptRule {
                folder: Some("Käufe/Receipts".into()),
                mark_read: true,
                ..rule(RuleField::From, "shop")
            },
            ScriptRule {
                star: true,
                ..rule(RuleField::To, "say \"hi\"")
            },
        ];
        let flags = Extensions {
            special_use: true,
            flags: true,
        };
        let s = script(&[], &rules, "Junk", flags);
        let body: Vec<&str> = s.lines().skip(2).collect();
        assert_eq!(
            body.join("\n"),
            "require [\"fileinto\", \"imap4flags\"];\n\
             if header :contains \"from\" \"shop\" {\n    \
             addflag \"\\\\Seen\";\n    \
             fileinto \"Käufe/Receipts\";\n    stop;\n}\n\
             if header :contains [\"to\", \"cc\"] \"say \\\"hi\\\"\" {\n    \
             addflag \"\\\\Flagged\";\n    stop;\n}"
        );
        // Blocked senders come first, and a server that cannot set flags
        // is not asked to.
        let s = script(
            &["spam@x.org".into()],
            &rules,
            "Junk",
            Extensions::default(),
        );
        assert!(s.find("spam@x.org") < s.find("shop"), "{s}");
        assert!(!s.contains("flag"), "{s}");
    }

    #[test]
    fn line_breaks_in_a_blocked_sender_are_dropped() {
        let blocked = vec!["a\r\nb@x.org".to_owned(), "@bad\n.example".to_owned()];
        let s = script(&blocked, &[], "Junk", Extensions::default());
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
