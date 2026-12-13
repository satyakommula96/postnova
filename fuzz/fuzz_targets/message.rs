//! A message as it comes from a server: headers, body, attachments,
//! Autocrypt header.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mail_core::{autocrypt, parse};

fuzz_target!(|raw: &[u8]| {
    let _ = parse::headers(1, raw, None, true, false);
    let body = parse::body(1, raw);
    for i in 0..body.attachments.len().min(8) {
        let _ = parse::attachment(raw, i);
    }
    let _ = autocrypt::from_message(raw);
    let _ = parse::preview(&body.text);
    let _ = parse::strip_quoted(&body.text);
});
