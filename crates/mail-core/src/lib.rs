// SPDX-License-Identifier: GPL-3.0-only

//! Mail backend for Postnova: accounts, IMAP sync into a local SQLite
//! cache, message bodies, flags and SMTP sending. Independent of the UI.

pub mod autoconfig;
pub mod autocrypt;
pub mod backend;
pub mod caldav;
pub mod calendar;
pub mod carddav;
pub mod compose;
pub mod config;
pub mod crypto;
pub mod dav;
pub mod db;
pub mod directory;
pub mod document;
pub mod error;
pub mod events;
pub mod google_calendar;
pub mod http;
pub mod imap;
pub mod links;
pub mod lookalike;
pub mod models;
pub mod notes;
pub mod oauth;
pub mod parse;
mod preview;
pub mod recurrence;
pub mod search;
pub mod secrets;
pub mod service;
pub mod sieve;
pub mod smtp;
mod tls;

pub use error::{Error, Result};

/// Takes a lock even if a task panicked while holding it, rather than
/// panicking in turn: the cache's writes are transactions, rolled back
/// when unfinished, and the other locks hold small maps that stay whole.
pub(crate) fn locked<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
pub use service::MailService;
