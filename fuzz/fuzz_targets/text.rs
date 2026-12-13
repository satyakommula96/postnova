//! Smaller things read from others: addresses, mailto links, search
//! queries, vCards, server XML, autoconfig files, folder names, links.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mail_core::{autoconfig, autocrypt, carddav, compose, dav, imap, links, parse, search};

fuzz_target!(|text: &str| {
    let _ = compose::parse_addresses(text);
    let _ = compose::from_mailto(text);
    let _ = compose::markdown_to_html(text);
    let _ = compose::split_saved(text, Some(text));
    let _ = search::Query::parse(text);
    let _ = carddav::read_vcard(text);
    let _ = dav::parse(text.as_bytes());
    let _ = autoconfig::parse_autoconfig(text, "Name", "me@example.org");
    let _ = autocrypt::parse(text);
    let _ = imap::decode_utf7(text);
    let _ = links::clean(text);
    let _ = parse::safe_file_name(text);
    let _ = parse::verification_code(text, text);
    let _ = mail_core::document::from_plain(text);
});
