// SPDX-License-Identifier: GPL-3.0-only

//! Account passwords. Stored in the desktop keyring (Secret Service), never in
//! the database.

use crate::locked;
use std::collections::HashMap;
use std::sync::Mutex;

use crate::error::{Error, Result};
use crate::models::AccountId;

const SERVICE: &str = "io.github.satyakommula96.Postnova";
/// Where passwords were kept before the app was renamed from "COSMIC Mail";
/// read when the new entry is missing, and copied under the new name.
const OLD_SERVICE: &str = "io.github.satyakommula96.CosmicMail";

pub trait SecretStore: Send + Sync {
    fn set(&self, account: AccountId, secret: &str) -> Result<()>;
    fn get(&self, account: AccountId) -> Result<String>;
    fn delete(&self, account: AccountId) -> Result<()>;
}

/// The system keyring.
pub struct Keyring {
    /// The database's keyring name (see `Db::keyring_name`): entries are
    /// `account-<name>-<id>`, or `account-<id>` when it is empty.
    name: String,
}

impl Keyring {
    /// The keyring for the database whose keyring name is `name`.
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }

    /// The keyring service: `POSTNOVA_KEYRING_SERVICE` when set, so a
    /// separate profile (`XDG_DATA_HOME` elsewhere, for development or
    /// screenshots) made before keyring names cannot read or overwrite the
    /// real accounts' passwords.
    fn service() -> Option<String> {
        std::env::var("POSTNOVA_KEYRING_SERVICE")
            .ok()
            .filter(|s| !s.is_empty())
    }

    fn user(&self, account: AccountId) -> String {
        if self.name.is_empty() {
            format!("account-{account}")
        } else {
            format!("account-{}-{account}", self.name)
        }
    }

    fn entry(&self, account: AccountId) -> Result<keyring::Entry> {
        let service = Self::service().unwrap_or_else(|| SERVICE.to_owned());
        self.entry_in(&service, account)
    }

    fn entry_in(&self, service: &str, account: AccountId) -> Result<keyring::Entry> {
        keyring::Entry::new(service, &self.user(account)).map_err(|e| Error::Secret(e.to_string()))
    }

    /// Passwords from before the app was renamed exist only for databases
    /// from then, which have no keyring name.
    fn may_have_old_entry(&self) -> bool {
        self.name.is_empty() && Self::service().is_none()
    }
}

impl SecretStore for Keyring {
    fn set(&self, account: AccountId, secret: &str) -> Result<()> {
        self.entry(account)?
            .set_password(secret)
            .map_err(keyring_error)
    }

    fn get(&self, account: AccountId) -> Result<String> {
        match self.entry(account)?.get_password() {
            Err(keyring::Error::NoEntry) if self.may_have_old_entry() => {
                // Saved before the rename: copied to the new name (the old
                // entry stays, for the old version until it is replaced).
                let secret = self
                    .entry_in(OLD_SERVICE, account)?
                    .get_password()
                    .map_err(keyring_error)?;
                let _ = self.set(account, &secret);
                Ok(secret)
            }
            result => result.map_err(keyring_error),
        }
    }

    fn delete(&self, account: AccountId) -> Result<()> {
        let mut services = vec![Self::service().unwrap_or_else(|| SERVICE.to_owned())];
        if self.may_have_old_entry() {
            services.push(OLD_SERVICE.to_owned());
        }
        for service in &services {
            match self.entry_in(service, account)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(e) => return Err(keyring_error(e)),
            }
        }
        Ok(())
    }
}

/// The keyring's failure as ours. With no keyring service at all it is
/// [`Error::NoKeyring`]; one the service itself had (no answer over D-Bus)
/// is [`Error::KeyringUnavailable`], worth trying again; a locked keyring
/// or a missing entry is neither.
fn keyring_error(e: keyring::Error) -> Error {
    match e {
        keyring::Error::PlatformFailure(ref cause) => {
            tracing::warn!("the keyring failed: {e}");
            if no_keyring_service(cause.as_ref()) {
                Error::NoKeyring
            } else {
                Error::KeyringUnavailable
            }
        }
        e => Error::Secret(e.to_string()),
    }
}

/// Whether D-Bus has no keyring service to hand the call to.
fn no_keyring_service(cause: &(dyn std::error::Error + 'static)) -> bool {
    use dbus_secret_service::Error as Ss;
    match cause.downcast_ref::<Ss>() {
        Some(Ss::Unavailable) => true,
        Some(Ss::Dbus(e)) => matches!(
            e.name(),
            Some(
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
            )
        ),
        _ => false,
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<AccountId, String>>);

impl SecretStore for MemoryStore {
    fn set(&self, account: AccountId, secret: &str) -> Result<()> {
        locked(&self.0).insert(account, secret.to_owned());
        Ok(())
    }

    fn get(&self, account: AccountId) -> Result<String> {
        locked(&self.0)
            .get(&account)
            .cloned()
            .ok_or(Error::NotFound("password"))
    }

    fn delete(&self, account: AccountId) -> Result<()> {
        locked(&self.0).remove(&account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_keyring_is_told_from_a_busy_one() {
        let failed = |name: &str, message: &str| {
            let e = dbus_secret_service::Error::Dbus(dbus::Error::new_custom(name, message));
            keyring_error(keyring::Error::PlatformFailure(Box::new(e)))
        };
        // Pop!_OS with GNOME Keyring started without its secrets part.
        assert!(matches!(
            failed(
                "org.freedesktop.DBus.Error.ServiceUnknown",
                "The name is not activatable"
            ),
            Error::NoKeyring
        ));
        // Restarting after a crash: worth asking again.
        assert!(matches!(
            failed(
                "org.freedesktop.DBus.Error.NoReply",
                "Did not receive a reply"
            ),
            Error::KeyringUnavailable
        ));
        let locked = keyring::Error::NoStorageAccess(Box::new(dbus_secret_service::Error::Locked));
        assert!(matches!(keyring_error(locked), Error::Secret(_)));
    }

    #[test]
    fn databases_with_names_never_share_an_entry() {
        assert_eq!(Keyring::new("").user(1), "account-1");
        assert_eq!(
            Keyring::new("0a1b2c3d4e5f6071").user(1),
            "account-0a1b2c3d4e5f6071-1"
        );
        assert_ne!(Keyring::new("aaaa").user(1), Keyring::new("bbbb").user(1));
    }
}
