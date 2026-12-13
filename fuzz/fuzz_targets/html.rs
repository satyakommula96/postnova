//! HTML from email bodies: made safe for a browser, turned into text and
//! blocks, quoted parts taken out.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mail_core::document;

fuzz_target!(|html: &str| {
    let _ = mail_render::for_browser(html, false);
    let _ = mail_render::inline_cid_images(
        html,
        &[("a@b".into(), "image/png".into(), vec![0x89, b'P'])],
    );
    let _ = document::from_html(html);
    let _ = document::strip_quoted_html(html);
});
