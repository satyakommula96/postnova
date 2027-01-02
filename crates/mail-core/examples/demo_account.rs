// SPDX-License-Identifier: GPL-3.0-only

//! Adds the demo account (the GreenMail mailbox filled by
//! `packaging/screenshots/seed_demo.py`, and the calendar filled by
//! `seed_dav.py`) to a separate profile, for
//! screenshots. Run it with that profile's environment:
//!
//! ```sh
//! export XDG_DATA_HOME=/tmp/postnova-demo/data XDG_CONFIG_HOME=/tmp/postnova-demo/config \
//!        XDG_CACHE_HOME=/tmp/postnova-demo/cache XDG_STATE_HOME=/tmp/postnova-demo/state \
//!        POSTNOVA_KEYRING_SERVICE=io.github.satyakommula96.Postnova.Demo
//! cargo run -p mail-core --example demo_account
//! ```
//!
//! `POSTNOVA_KEYRING_SERVICE` is required: it keeps the demo's password
//! apart from the real ones. `--remove` takes the demo account away again,
//! with its password.

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};

fn main() {
    if std::env::var_os("POSTNOVA_KEYRING_SERVICE").is_none()
        || std::env::var_os("XDG_DATA_HOME").is_none()
    {
        eprintln!("set XDG_DATA_HOME and POSTNOVA_KEYRING_SERVICE to a separate profile first");
        std::process::exit(1);
    }
    let server = |port| ServerConfig {
        host: "127.0.0.1".into(),
        port,
        security: Security::None,
    };
    let config = AccountConfig {
        // The demo calendar and address book (a local Stalwart,
        // packaging/screenshots/README.md).
        carddav: Some("http://127.0.0.1:18081/.well-known/carddav".into()),
        caldav: Some("http://127.0.0.1:18081/.well-known/caldav".into()),
        aliases: Vec::new(),
        sieve: None,
        auth: Default::default(),
        signature: "Alex Morgan\nLumenworks".into(),
        label: "Work".into(),
        name: "Alex Morgan".into(),
        email: "alex@example.com".into(),
        username: "alex@example.com".into(),
        imap: server(3143),
        smtp: server(3025),
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let service = MailService::open_default().unwrap();
        if std::env::args().any(|a| a == "--remove") {
            for account in service.accounts().unwrap() {
                service.remove_account(account.id).unwrap();
            }
            println!("demo profile emptied");
            return;
        }
        if service.accounts().unwrap().is_empty() {
            let account = service.add_account(config, "demo".into()).await.unwrap();
            service.sync_account(account.id).await.unwrap();
        }
        println!(
            "demo profile ready: {} account(s)",
            service.accounts().unwrap().len()
        );
    });
}
