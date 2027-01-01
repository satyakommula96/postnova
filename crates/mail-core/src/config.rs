// SPDX-License-Identifier: GPL-3.0-only

//! Server settings for an account, plus presets for common providers.

use serde::{Deserialize, Serialize};

use crate::models::{Address, MessageSummary};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Security {
    /// TLS from the first byte (IMAPS 993, SMTPS 465).
    Tls,
    /// Plain connection upgraded with STARTTLS (IMAP 143, SMTP 587).
    StartTls,
    /// No encryption. Only for local bridges and test servers.
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// How the account signs in to its servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Auth {
    /// Password (or app password) kept in the keyring.
    #[default]
    Password,
    /// Browser sign-in with Google.
    Google,
    /// Browser sign-in with Microsoft.
    Microsoft,
    /// Browser sign-in with another OAuth 2.0 server.
    Custom(crate::oauth::Provider),
}

impl Auth {
    pub fn is_oauth(&self) -> bool {
        !matches!(self, Auth::Password)
    }

    /// The OAuth provider to use, or why there is none.
    pub fn provider(&self) -> std::result::Result<crate::oauth::Provider, String> {
        match self {
            Auth::Password => Err("this account uses a password".into()),
            Auth::Google => crate::oauth::Builtin::Google.provider(),
            Auth::Microsoft => crate::oauth::Builtin::Microsoft.provider(),
            Auth::Custom(p) => Ok(p.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountConfig {
    /// Display name used in the From header.
    pub name: String,
    pub email: String,
    /// Login user name; usually the email address.
    pub username: String,
    pub imap: ServerConfig,
    pub smtp: ServerConfig,
    #[serde(default)]
    pub auth: Auth,
    /// Added below new messages and replies, after a "-- " line.
    #[serde(default)]
    pub signature: String,
    /// Short name for the account in the app ("Work", "Personal"); the
    /// display name is used when empty.
    #[serde(default)]
    pub label: String,
    /// Other addresses the account sends from ("Send mail as"), each with
    /// a name of its own or, without one, the account's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<Address>,
    /// Where to look for address books (CardDAV); by default
    /// `/.well-known/carddav` on the account's server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carddav: Option<String>,
    /// Where to look for calendars (CalDAV); by default
    /// `/.well-known/caldav` on the account's server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caldav: Option<String>,
    /// The ManageSieve server for server-side filters; by default the
    /// incoming server's host on port 4190.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sieve: Option<ServerConfig>,
}

impl AccountConfig {
    /// Every address of the account: its own, then its aliases.
    pub fn addresses(&self) -> Vec<String> {
        std::iter::once(&self.email)
            .chain(self.aliases.iter().map(|a| &a.email))
            .cloned()
            .collect()
    }

    /// Whether `email` is one of the account's addresses.
    pub fn owns(&self, email: &str) -> bool {
        self.email.eq_ignore_ascii_case(email)
            || self
                .aliases
                .iter()
                .any(|a| a.email.eq_ignore_ascii_case(email))
    }

    /// The name and address a message goes out from: the account's own, or
    /// its alias `from`. `None` when `from` is not (or no longer) one of
    /// its addresses: never another one in its place.
    pub fn sender(&self, from: Option<&str>) -> Option<Address> {
        let own = |email: &str, name: Option<&String>| Address {
            name: Some(name.unwrap_or(&self.name).clone()),
            email: email.to_owned(),
        };
        match from {
            None => Some(own(&self.email, None)),
            Some(from) if self.email.eq_ignore_ascii_case(from) => Some(own(&self.email, None)),
            Some(from) => self
                .aliases
                .iter()
                .find(|a| a.email.eq_ignore_ascii_case(from))
                .map(|a| own(&a.email, a.name.as_ref().filter(|n| !n.is_empty()))),
        }
    }

    /// The alias an answer to `message` goes out from: the one it was sent
    /// to, or, for one of my own, sent from. `None`: the account's own
    /// address, also when the message names both.
    pub fn alias_for(&self, message: &MessageSummary) -> Option<String> {
        let addressed: Vec<&Address> = if self.owns(&message.from.email) {
            vec![&message.from]
        } else {
            message.to.iter().chain(&message.cc).collect()
        };
        let has = |email: &str| {
            addressed
                .iter()
                .any(|a| a.email.eq_ignore_ascii_case(email))
        };
        if has(&self.email) {
            return None;
        }
        self.aliases
            .iter()
            .find(|a| has(&a.email))
            .map(|a| a.email.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    pub label: &'static str,
    pub domains: &'static [&'static str],
    /// Registrable domains of the provider's MX hosts, for custom domains
    /// hosted there (e.g. Google Workspace).
    pub mail_hosts: &'static [&'static str],
    pub imap: (&'static str, u16, Security),
    pub smtp: (&'static str, u16, Security),
    /// Shown next to the password field, e.g. that an app password is needed.
    pub hint: Option<&'static str>,
    /// Password sign-in is switched off; only OAuth works.
    pub oauth_only: bool,
    /// Where to make an app password, for providers that refuse the
    /// account's normal password over IMAP.
    pub app_password_url: Option<&'static str>,
    /// Where the provider's address books (CardDAV) and calendars (CalDAV)
    /// are found. `None`: none Postnova can use with the mail login.
    pub carddav: Option<&'static str>,
    pub caldav: Option<&'static str>,
    /// The address books and calendars take only the provider's own
    /// sign-in (OAuth), not the mail password. `{email}` in their
    /// addresses stands for the account's address.
    pub dav_needs_oauth: bool,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        label: "Outlook / Microsoft 365",
        domains: &["outlook.com", "hotmail.com", "live.com", "msn.com"],
        mail_hosts: &["outlook.com"],
        imap: ("outlook.office365.com", 993, Security::Tls),
        smtp: ("smtp.office365.com", 587, Security::StartTls),
        hint: Some("Microsoft accounts sign in on Microsoft's own page."),
        oauth_only: true,
        app_password_url: None,
        carddav: None,
        caldav: None,
        dav_needs_oauth: false,
    },
    Preset {
        label: "Zoho Mail",
        domains: &["zoho.com", "zohomail.com"],
        mail_hosts: &["zoho.com", "zoho.eu"],
        imap: ("imap.zoho.com", 993, Security::Tls),
        smtp: ("smtp.zoho.com", 465, Security::Tls),
        hint: Some("Use an app password if two-factor sign-in is on."),
        oauth_only: false,
        app_password_url: None,
        carddav: None,
        caldav: None,
        dav_needs_oauth: false,
    },
    Preset {
        label: "Gmail",
        mail_hosts: &["google.com", "googlemail.com"],
        domains: &["gmail.com", "googlemail.com"],
        imap: ("imap.gmail.com", 993, Security::Tls),
        smtp: ("smtp.gmail.com", 465, Security::Tls),
        hint: Some("Gmail needs an app password, not your usual Google password."),
        oauth_only: false,
        app_password_url: Some("https://myaccount.google.com/apppasswords"),
        carddav: Some("https://www.googleapis.com/.well-known/carddav"),
        // The principal of the primary calendar, whose ID is the address.
        caldav: Some("https://apidata.googleusercontent.com/caldav/v2/{email}/user"),
        dav_needs_oauth: true,
    },
    Preset {
        label: "Fastmail",
        mail_hosts: &["messagingengine.com"],
        domains: &["fastmail.com", "fastmail.fm"],
        imap: ("imap.fastmail.com", 993, Security::Tls),
        smtp: ("smtp.fastmail.com", 465, Security::Tls),
        hint: Some("Use an app password."),
        oauth_only: false,
        app_password_url: None,
        carddav: Some("https://carddav.fastmail.com/.well-known/carddav"),
        caldav: Some("https://caldav.fastmail.com/.well-known/caldav"),
        dav_needs_oauth: false,
    },
    Preset {
        label: "iCloud",
        mail_hosts: &["icloud.com"],
        domains: &["icloud.com", "me.com", "mac.com"],
        imap: ("imap.mail.me.com", 993, Security::Tls),
        smtp: ("smtp.mail.me.com", 587, Security::StartTls),
        hint: Some("Use an app-specific password."),
        oauth_only: false,
        app_password_url: Some("https://account.apple.com/account/manage"),
        carddav: Some("https://contacts.icloud.com/.well-known/carddav"),
        caldav: Some("https://caldav.icloud.com/.well-known/caldav"),
        dav_needs_oauth: false,
    },
    Preset {
        label: "Yahoo",
        mail_hosts: &["yahoodns.net"],
        domains: &["yahoo.com", "ymail.com"],
        imap: ("imap.mail.yahoo.com", 993, Security::Tls),
        smtp: ("smtp.mail.yahoo.com", 465, Security::Tls),
        hint: Some("Use an app password."),
        oauth_only: false,
        app_password_url: Some("https://login.yahoo.com/account/security"),
        carddav: Some("https://carddav.address.yahoo.com/.well-known/carddav"),
        caldav: Some("https://caldav.calendar.yahoo.com/.well-known/caldav"),
        dav_needs_oauth: false,
    },
    Preset {
        label: "Mailbox.org",
        mail_hosts: &["mailbox.org"],
        domains: &["mailbox.org"],
        imap: ("imap.mailbox.org", 993, Security::Tls),
        smtp: ("smtp.mailbox.org", 465, Security::Tls),
        hint: None,
        oauth_only: false,
        app_password_url: None,
        carddav: Some("https://dav.mailbox.org/.well-known/carddav"),
        caldav: Some("https://dav.mailbox.org/.well-known/caldav"),
        dav_needs_oauth: false,
    },
    Preset {
        label: "Proton Mail Bridge",
        mail_hosts: &["protonmail.ch"],
        domains: &["proton.me", "protonmail.com", "protonmail.ch", "pm.me"],
        imap: ("127.0.0.1", 1143, Security::StartTls),
        smtp: ("127.0.0.1", 1025, Security::StartTls),
        hint: Some(
            "Proton Mail works through Proton Mail Bridge, which needs a paid Proton plan. \
             Keep Bridge running and use the password it shows, not your Proton password.",
        ),
        oauth_only: false,
        app_password_url: None,
        carddav: None,
        caldav: None,
        dav_needs_oauth: false,
    },
];

/// The preset whose domain matches the address, if any.
pub fn preset_for_email(email: &str) -> Option<&'static Preset> {
    let domain = email.rsplit_once('@')?.1.to_ascii_lowercase();
    PRESETS
        .iter()
        .find(|p| p.domains.contains(&domain.as_str()))
}

/// The preset whose incoming server is `host`: the provider an account
/// really uses, custom domains included.
pub fn preset_for_server(host: &str) -> Option<&'static Preset> {
    PRESETS
        .iter()
        .find(|p| p.imap.0.eq_ignore_ascii_case(host.trim_end_matches('.')))
}

/// The preset for a custom domain whose mail is hosted by a known provider,
/// given the registrable domain of its MX host.
pub fn preset_for_mail_host(host_domain: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.mail_hosts.contains(&host_domain))
}

impl Preset {
    pub fn config(&self, name: &str, email: &str) -> AccountConfig {
        let server = |(host, port, security): (&str, u16, Security)| ServerConfig {
            host: host.into(),
            port,
            security,
        };
        AccountConfig {
            carddav: None,
            caldav: None,
            aliases: Vec::new(),
            sieve: None,
            auth: Default::default(),
            signature: String::new(),
            label: String::new(),
            name: name.into(),
            email: email.into(),
            username: email.into(),
            imap: server(self.imap),
            smtp: server(self.smtp),
        }
    }
}

/// A best guess for unknown domains: imap.<domain> and smtp.<domain>.
pub fn guess_config(name: &str, email: &str) -> AccountConfig {
    let domain = email.rsplit_once('@').map(|(_, d)| d).unwrap_or_default();
    AccountConfig {
        carddav: None,
        caldav: None,
        aliases: Vec::new(),
        sieve: None,
        auth: Default::default(),
        signature: String::new(),
        label: String::new(),
        name: name.into(),
        email: email.into(),
        username: email.into(),
        imap: ServerConfig {
            host: format!("imap.{domain}"),
            port: 993,
            security: Security::Tls,
        },
        smtp: ServerConfig {
            host: format!("smtp.{domain}"),
            port: 465,
            security: Security::Tls,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_go_out_from_the_address_written_to() {
        let person = |email: &str| Address {
            name: None,
            email: email.into(),
        };
        let mut config = guess_config("Ada", "ada@example.org");
        config.aliases = vec![person("shop@alias.example"), person("help@alias.example")];
        let message = |from: &str, to: &[&str], cc: &[&str]| MessageSummary {
            from: person(from),
            to: to.iter().map(|e| person(e)).collect(),
            cc: cc.iter().map(|e| person(e)).collect(),
            ..crate::compose::tests::original()
        };
        let alias = |m: MessageSummary| config.alias_for(&m);
        assert_eq!(
            alias(message("bob@x.org", &["Shop@Alias.example"], &[])).as_deref(),
            Some("shop@alias.example")
        );
        assert_eq!(
            alias(message(
                "bob@x.org",
                &["eve@x.org"],
                &["help@alias.example"]
            ))
            .as_deref(),
            Some("help@alias.example")
        );
        // To the account itself, also beside an alias; or to neither (a list).
        let both = ["shop@alias.example", "ada@example.org"];
        assert_eq!(alias(message("bob@x.org", &both, &[])), None);
        assert_eq!(alias(message("bob@x.org", &["list@x.org"], &[])), None);
        // Going on from my own message: as it was sent.
        assert_eq!(
            alias(message("help@alias.example", &["bob@x.org"], &[])).as_deref(),
            Some("help@alias.example")
        );
        assert_eq!(
            alias(message("ada@example.org", &["shop@alias.example"], &[])),
            None
        );
    }

    #[test]
    fn accounts_saved_with_a_protocol_still_load() {
        // Accounts saved while Postnova also spoke JMAP carry a "protocol"
        // field; it is ignored now that every account uses IMAP and SMTP.
        let fresh = guess_config("Ada", "ada@example.org");
        let mut saved = serde_json::to_value(&fresh).unwrap();
        saved["protocol"] = "imap".into();
        let config: AccountConfig = serde_json::from_value(saved).unwrap();
        assert_eq!(config, fresh);
    }

    #[test]
    fn finds_preset_case_insensitively() {
        assert_eq!(
            preset_for_email("Someone@GMail.com").unwrap().label,
            "Gmail"
        );
        assert!(preset_for_email("me@example.org").is_none());
        assert_eq!(preset_for_mail_host("google.com").unwrap().label, "Gmail");
        assert!(preset_for_mail_host("outlook.com").unwrap().oauth_only);
        // Its own addresses, and custom domains whose mail it receives.
        let mailbox = preset_for_email("me@mailbox.org").unwrap();
        assert_eq!(mailbox.imap, ("imap.mailbox.org", 993, Security::Tls));
        assert_eq!(mailbox.smtp, ("smtp.mailbox.org", 465, Security::Tls));
        assert_eq!(
            preset_for_mail_host("mailbox.org").unwrap().label,
            "Mailbox.org"
        );
    }

    #[test]
    fn guesses_hosts_from_domain() {
        let c = guess_config("Me", "me@example.org");
        assert_eq!(c.imap.host, "imap.example.org");
        assert_eq!(c.smtp.host, "smtp.example.org");
    }
}
