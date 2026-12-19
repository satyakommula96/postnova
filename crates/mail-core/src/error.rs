// SPDX-License-Identifier: GPL-3.0-only

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("IMAP: {0}")]
    Imap(#[from] async_imap::error::Error),
    #[error("SMTP: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),
    #[error("could not build message: {0}")]
    Message(String),
    /// A folder that cannot be changed as asked, and why.
    #[error("{0}")]
    Folder(String),
    #[error("network: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS: {0}")]
    Tls(String),
    #[error("password storage: {0}")]
    Secret(String),
    /// The system keyring did not answer (it restarts after a crash, as
    /// one did after a suspend). The details go to the log.
    #[error("the system keyring did not answer; it may be restarting, so try again in a moment")]
    KeyringUnavailable,
    /// No keyring service runs to keep passwords in (D-Bus knows no
    /// `org.freedesktop.secrets`): a fresh system may lack one, or start
    /// GNOME Keyring without its secrets part.
    #[error(
        "no keyring is available to keep the password in; install or start one (GNOME Keyring, KWallet or KeePassXC), then try again"
    )]
    NoKeyring,
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("the server rejected the login: {0}")]
    Auth(String),
    /// The server has as many connections to the account as it allows
    /// (Gmail: 15, counting every mail app on every device).
    #[error("too many connections to this account are open; trying again shortly")]
    TooManyConnections,
    #[error("timed out")]
    Timeout,
    #[error("the DAV server answered {0}")]
    Dav(u16),
    #[error("{0}")]
    Web(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Safe to send again by itself: the message certainly did not reach
    /// the server. Either the server could not be reached at all (no
    /// network, unknown host, connection refused), or it answered that it
    /// cannot take the message now (an SMTP 4xx reply). A connection that
    /// broke or timed out part-way is not: the server may have accepted the
    /// message, and sending again could deliver it twice.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Smtp(e) => e.is_transient() || never_connected(e),
            Self::Io(e) => unreachable_io(e),
            _ => false,
        }
    }

    /// The network is the problem (no connection, unknown host, a dropped
    /// or timed-out connection), not the account or the server's answer:
    /// shown as being offline, and tried again soon.
    pub fn is_network(&self) -> bool {
        match self {
            Self::Io(_) | Self::Timeout => true,
            Self::Imap(
                async_imap::error::Error::Io(_) | async_imap::error::Error::ConnectionLost,
            ) => true,
            Self::Smtp(e) => never_connected(e) || e.is_timeout(),
            _ => false,
        }
    }

    /// The IMAP server could not do it just now, though nothing is wrong with
    /// what was asked: Gmail's `NO System Error`, often on a connection it
    /// has given up on, or `[UNAVAILABLE]` (RFC 5530). Worth trying again on
    /// a new connection.
    pub fn is_temporary(&self) -> bool {
        if matches!(self, Self::TooManyConnections) {
            return true;
        }
        let Self::Imap(async_imap::error::Error::No(answer)) = self else {
            return false;
        };
        let answer = answer.to_ascii_lowercase();
        ["system error", "[unavailable]", "temporary", "try again"]
            .iter()
            .any(|sign| answer.contains(sign))
    }

    /// The message may have gone out although sending reported a failure
    /// (the connection broke or timed out after it was handed over).
    pub fn may_have_been_sent(&self) -> bool {
        match self {
            Self::Smtp(e) => {
                !(e.is_transient() || e.is_permanent() || e.is_client() || e.is_tls())
                    && !never_connected(e)
            }
            Self::Io(e) => !unreachable_io(e),
            Self::Timeout => true,
            _ => false,
        }
    }
}

/// An I/O error from failing to reach the host, before anything was sent.
fn unreachable_io(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        e.kind(),
        ConnectionRefused | HostUnreachable | NetworkUnreachable | AddrNotAvailable | NotFound
    ) || name_lookup_failed(&e.to_string())
}

fn name_lookup_failed(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("lookup address")
        || m.contains("name or service not known")
        || m.contains("name resolution")
        || m.contains("no address associated")
        || m.contains("nodename nor servname")
}

/// The SMTP error came from not reaching the server at all.
fn never_connected(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = source {
        if let Some(io) = err.downcast_ref::<std::io::Error>()
            && unreachable_io(io)
        {
            return true;
        }
        if name_lookup_failed(&err.to_string()) {
            return true;
        }
        source = err.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::Error;
    use std::io::{Error as Io, ErrorKind};

    #[test]
    fn only_unsent_mail_is_retried() {
        assert!(Error::Io(Io::from(ErrorKind::ConnectionRefused)).is_retryable());
        assert!(Error::Io(Io::other("failed to lookup address information")).is_retryable());
        // Broke part-way: maybe delivered.
        for kind in [
            ErrorKind::ConnectionReset,
            ErrorKind::UnexpectedEof,
            ErrorKind::TimedOut,
        ] {
            let e = Error::Io(Io::from(kind));
            assert!(!e.is_retryable() && e.may_have_been_sent(), "{kind:?}");
        }
        assert!(!Error::Timeout.is_retryable());
        assert!(!Error::Auth("bad password".into()).is_retryable());
        assert!(Error::Io(Io::other("failed to lookup address information")).is_network());
        assert!(Error::Timeout.is_network());
        assert!(!Error::Auth("bad password".into()).is_network());
    }

    #[test]
    fn temporary_refusals_are_told_apart() {
        let no = |answer: &str| Error::Imap(async_imap::error::Error::No(answer.into()));
        assert!(no("A0791 NO System Error (Failure)").is_temporary());
        assert!(no("A1 NO [UNAVAILABLE] Backend down").is_temporary());
        assert!(!no("A1 NO [NONEXISTENT] Unknown Mailbox").is_temporary());
        assert!(!no("A1 NO [OVERQUOTA] Mailbox full").is_temporary());
        assert!(!Error::Timeout.is_temporary());
        assert!(Error::TooManyConnections.is_temporary());
    }
}
