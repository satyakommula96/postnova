//! An email laid out and painted as the reader does: Blitz's layout and
//! Postnova's fix-ups of it (tables, long words, dark colours), at a
//! narrow and a wide width.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    // The first byte picks the width and colours; the rest is the page.
    let Some((&pick, html)) = input.split_first() else {
        return;
    };
    // Long pages only take longer, not further.
    if html.len() > 16 * 1024 {
        return;
    }
    let html = String::from_utf8_lossy(html);
    let width = [320, 700, 1400][usize::from(pick % 3)];
    mail_render::render_now(&html, width, pick & 4 != 0);
});
