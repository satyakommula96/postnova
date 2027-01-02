// SPDX-License-Identifier: GPL-3.0-only

use super::*;

fn opts(allow_remote: bool) -> Options {
    Options {
        width: 400,
        scale: 1.0,
        allow_remote,
        dark: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_image_server_does_not_hold_up_other_messages() {
    // A server that accepts and never answers.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            held.push(stream);
        }
    });
    let renderer = Renderer::new();
    let slow = renderer.clone();
    let slow = tokio::spawn(async move {
        let html = format!("<p>hi</p><img src=\"http://127.0.0.1:{port}/a.png\">");
        slow.render(1, html, opts(true)).await
    });
    // Give the slow render time to start waiting.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    let quick = renderer
        .render(2, "<p>quick</p>".into(), opts(false))
        .await
        .expect("renders");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "waited {:?} behind the slow message",
        started.elapsed()
    );
    assert!(quick.height > 0);
    assert!(!slow.is_finished(), "the slow message is still waiting");
    slow.abort();
}

fn pixel(page: &Page, x: u32, y: u32) -> [u8; 4] {
    let mut y = y;
    for strip in &page.tiles {
        if y < strip.height {
            assert!(x < strip.width, "pixel beside a narrow strip");
            let i = ((y * strip.width + x) * 4) as usize;
            return strip.pixels[i..i + 4].try_into().unwrap();
        }
        y -= strip.height;
    }
    panic!("pixel outside the page");
}

#[tokio::test]
async fn renders_css_and_finds_links() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0">
        <div style="background:#ff0000;height:100px">x</div>
        <a href="https://example.org/a" style="display:block;height:50px;background:#0000ff">link</a>
        <div style="height:500px"></div></body>"#;
    let page = renderer
        .render_all(7, html.into(), opts(false))
        .await
        .unwrap();
    assert_eq!(page.width, 400);
    assert!(
        page.height >= 650,
        "whole page is painted, got {}",
        page.height
    );
    let red = pixel(&page, 200, 50);
    assert!(
        red[0] > 200 && red[1] < 50 && red[2] < 50,
        "CSS background applied: {red:?}"
    );
    assert_eq!(
        renderer.link_at(7, 200.0, 120.0).await.as_deref(),
        Some("https://example.org/a")
    );
    assert_eq!(renderer.link_at(7, 200.0, 50.0).await, None);
}

#[tokio::test]
async fn wide_layouts_get_their_natural_width() {
    let renderer = Renderer::new();
    let html = r#"<table width="1000" style="width:1000px"><tr><td>wide</td></tr></table>"#;
    let page = renderer
        .render_all(2, html.into(), opts(false))
        .await
        .unwrap();
    assert!(
        page.width >= 1000,
        "laid out wider than the pane, got {}",
        page.width
    );
    let narrow = renderer
        .render_all(3, "<p>short</p>".into(), opts(false))
        .await
        .unwrap();
    assert_eq!(narrow.width, 400);
}

#[tokio::test]
async fn dark_mode_inverts_lightness_but_keeps_images() {
    let renderer = Renderer::new();
    let red = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let html = format!(
        r#"<body style="margin:0;background:#ffffff"><div style="height:40px"></div>
           <img src="{red}" style="display:block;width:40px;height:40px"></body>"#
    );
    let options = Options {
        dark: true,
        ..opts(false)
    };
    let page = renderer.render_all(10, html, options).await.unwrap();
    let paper = pixel(&page, 200, 10);
    assert!(
        paper[0] < 60 && paper[1] < 60 && paper[2] < 60,
        "dark paper, got {paper:?}"
    );
    let image = pixel(&page, 20, 60);
    assert!(
        image[0] > 200 && image[1] < 60,
        "image kept red, got {image:?}"
    );
}

#[tokio::test]
async fn dark_mode_darkens_the_page_around_round_pictures() {
    let renderer = Renderer::new();
    let red = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let circle = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='40' height='40'%3E%3Ccircle cx='20' cy='20' r='20' fill='red'/%3E%3C/svg%3E";
    let html = format!(
        r#"<body style="margin:0"><img src="{red}" style="display:block;width:40px;height:40px;border-radius:50%"><img src="{circle}" style="display:block"></body>"#
    );
    let options = Options {
        dark: true,
        ..opts(false)
    };
    let page = renderer.render_all(11, html, options).await.unwrap();
    for top in [0, 40] {
        for (x, y) in [(0, 0), (39, 0), (0, 39), (39, 39), (3, 3)] {
            let corner = pixel(&page, x, top + y);
            assert!(corner[0] < 60, "corner {x},{y} at {top}: {corner:?}");
        }
        let middle = pixel(&page, 20, top + 20);
        assert!(middle[0] > 200 && middle[1] < 60, "at {top}: {middle:?}");
        // No light ring where the picture meets the page.
        for x in 0..40 {
            let edge = pixel(&page, x, top + 8);
            assert!(edge[1] < 70, "ring at {x}, {top}: {edge:?}");
        }
    }
}

#[tokio::test]
async fn pictures_aligned_to_the_middle_sit_beside_their_text() {
    let renderer = Renderer::new();
    let red = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let mut heights = Vec::new();
    for (key, align) in [(12, ""), (13, r#"align="middle""#)] {
        let html = format!(
            r#"<body style="margin:0"><div style="font-size:40px;line-height:40px">x<img src="{red}" {align} width="100" height="100"></div></body>"#
        );
        let page = renderer.render_all(key, html, opts(false)).await.unwrap();
        heights.push(page.height);
    }
    // On the baseline, the picture makes the line taller than beside it.
    assert!(heights[1] < heights[0], "{heights:?}");
}

#[tokio::test]
async fn lines_under_cells_of_a_collapsed_table_are_drawn() {
    let renderer = Renderer::new();
    let cell = r#"<td style="border-bottom:2px solid #ff0000;height:20px;padding:0"></td>"#;
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse"><tr>{cell}{cell}</tr><tr>{cell}{cell}</tr></table></body>"#
    );
    let page = renderer.render_all(20, html, opts(false)).await.unwrap();
    let red = |y: u32| pixel(&page, 100, y)[..3] == [255, 0, 0];
    assert!((18..24).any(red), "line under the first row");
    assert!((40..46).any(red), "line under the second row");
}

#[tokio::test]
async fn collapsed_lines_take_their_own_cells_colour() {
    // A dark header's border was drawn on every line of the table.
    let renderer = Renderer::new();
    let head = r#"<th style="border:2px solid #0000ff;height:20px;padding:0"></th>"#;
    let cell = r#"<td style="border:2px solid #ff0000;height:20px;padding:0"></td>"#;
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse"><tr>{head}{head}</tr><tr>{cell}{cell}</tr><tr>{cell}{cell}</tr></table></body>"#
    );
    let page = renderer.render_all(21, html, opts(false)).await.unwrap();
    let red = |y: u32| {
        let p = pixel(&page, 100, y);
        p[0] > 200 && p[1] < 80 && p[2] < 80
    };
    let blue = |y: u32| {
        let p = pixel(&page, 100, y);
        p[0] < 80 && p[1] < 80 && p[2] > 200
    };
    assert!((0..4).any(blue), "the header's own line is blue");
    assert!(
        (40..page.height).any(red),
        "lines between body rows are red"
    );
    assert!(!(40..page.height).any(blue), "no blue line in the body");
}

#[tokio::test]
async fn header_rows_follow_a_tables_rounded_corners() {
    // A table clipping its content to rounded corners, with a dark header
    // row: the row's background stays inside the corners, as in a browser.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0;background:#ffffff"><table style="width:100%;border-collapse:collapse;border:1px solid #e2e8f0;border-radius:12px;overflow:hidden">
        <tr style="background-color:#000000"><th style="border:1px solid #334155;height:30px"></th></tr>
        <tr><td style="border:1px solid #e2e8f0;height:30px"></td></tr></table></body>"#;
    let page = renderer
        .render_all(22, html.into(), opts(false))
        .await
        .unwrap();
    let corner = pixel(&page, 1, 1);
    assert!(corner[0] > 200, "the corner is page, got {corner:?}");
    let middle = pixel(&page, 100, 15);
    assert!(middle[0] < 60, "the header is dark, got {middle:?}");
}

#[tokio::test]
async fn accent_bars_on_rounded_boxes_are_drawn() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><div style="border-left:6px solid #0000ff;border-radius:8px;background:#eeeeee;height:40px"></div></body>"#;
    let page = renderer
        .render_all(21, html.into(), opts(false))
        .await
        .unwrap();
    assert_eq!(pixel(&page, 2, 20)[..3], [0, 0, 255], "the bar shows");
}

#[tokio::test]
async fn dragging_selects_text_and_repaints_it() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0;font-size:20px">
        <div style="height:200px"></div>
        <h1 style="margin:0;font-size:30px">Heading here</h1>
        <p style="margin:0">A paragraph of words to select.</p></body>"#;
    let page = renderer
        .render_all(24, html.into(), opts(false))
        .await
        .unwrap();
    let selection = renderer
        .select(
            24,
            page.generation,
            Some(((2.0, 210.0), (390.0, 248.0))),
            Unit::Character,
            all(&page),
        )
        .await
        .unwrap();
    let text = selection.text.expect("text is selected");
    assert!(text.contains("Heading here"), "{text:?}");
    assert!(text.contains("A paragraph"), "{text:?}");
    let patch = selection
        .patches
        .first()
        .expect("the selection is repainted");
    assert!(
        patch.top >= 190 && patch.top <= 205,
        "only its rows: {}",
        patch.top
    );
    let highlighted = patch
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[2] > p[0].saturating_add(40))
        .count();
    assert!(highlighted > 100, "a highlight is painted");
    let cleared = renderer
        .select(24, page.generation, None, Unit::Character, all(&page))
        .await
        .unwrap();
    assert!(cleared.text.is_none());
    assert!(!cleared.patches.is_empty(), "the highlight is painted away");
}

#[test]
fn a_word_is_what_one_copies() {
    use crate::selection::{paragraph_at, word_at};
    // The word at the first character of `at`.
    let word = |text: &'static str, at: &str| &text[word_at(text, text.find(at).unwrap())];
    let text = "Code ZX-4471-908, see me@example.com. It's 12.50 (a\u{200B}B) – ok";
    assert_eq!(word(text, "4471"), "ZX-4471-908");
    assert_eq!(word(text, "-908"), "ZX-4471-908");
    assert_eq!(word(text, "Code"), "Code");
    assert_eq!(word(text, "@"), "me@example.com");
    assert_eq!(word(text, "It"), "It's");
    assert_eq!(word(text, "12"), "12.50");
    assert_eq!(word(text, "a\u{200B}"), "a\u{200B}B");
    // After its last letter, as when that is clicked on its right half.
    assert_eq!(&text[word_at(text, 4)], "Code");
    assert_eq!(word("राम हिन्दी में", "न्दी"), "हिन्दी");
    assert_eq!(word("x -- y", "-"), "-");
    assert_eq!(word("a\u{200B}/\u{200B}b.c", "c"), "a\u{200B}/\u{200B}b.c");
    assert_eq!(word_at("", 0), 0..0);
    for text in ["-", ".a", "a-", "日本語", "\u{200B}", "é-ü"] {
        for (at, _) in text.char_indices().chain([(text.len(), ' ')]) {
            assert!(text.get(word_at(text, at)).is_some(), "{text:?} at {at}");
        }
    }
    let text = "one two\nthree four\n";
    assert_eq!(&text[paragraph_at(text, 4)], "one two");
    assert_eq!(&text[paragraph_at(text, 7)], "one two");
    assert_eq!(&text[paragraph_at(text, 8)], "three four");
    assert_eq!(&text[paragraph_at(text, text.len())], "");
}

#[tokio::test]
async fn clicks_select_words_and_paragraphs() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0;font-size:20px;line-height:30px">
        <p style="margin:0">ZX-<b>4471</b>-908 is here<br>and more</p>
        <p style="margin:0">Last words</p></body>"#;
    let page = renderer
        .render_all(25, html.into(), opts(false))
        .await
        .unwrap();
    let select = async |from, to, unit| {
        let selection = renderer
            .select(25, page.generation, Some((from, to)), unit, all(&page))
            .await
            .unwrap();
        selection.text.unwrap_or_default()
    };
    let (first, last) = ((50.0, 15.0), (12.0, 75.0));
    assert_eq!(select(first, first, Unit::Word).await, "ZX-4471-908");
    assert_eq!(
        select(first, first, Unit::Paragraph).await,
        "ZX-4471-908 is here"
    );
    // Dragged on, by whole words, down and up.
    let both = select(first, last, Unit::Word).await;
    assert!(
        both.starts_with("ZX-") && both.ends_with("Last"),
        "{both:?}"
    );
    assert_eq!(select(last, first, Unit::Word).await, both);
}

#[tokio::test]
async fn only_wide_content_is_painted_wider_than_the_pane() {
    // A wide table between text: the text stays at the pane's width and
    // only the table's stretch is painted wider (to scroll on its own).
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0">
        <p style="height:300px;margin:0">text</p>
        <table style="width:900px;height:100px;background:#00ff00"><tr><td>wide</td></tr></table>
        <p style="height:300px;margin:0">more text</p></body>"#;
    let page = renderer
        .render_all(23, html.into(), opts(false))
        .await
        .unwrap();
    let shape: Vec<(u32, bool)> = page.tiles.iter().map(|s| (s.width, s.wide)).collect();
    assert_eq!(shape, [(400, false), (900, true), (400, false)]);
    assert!(
        page.tiles[1].height >= 100,
        "the whole table is in the wide strip"
    );
    assert_eq!(
        pixel(&page, 850, 350)[..3],
        [0, 255, 0],
        "the table's far end"
    );
}

#[tokio::test]
async fn long_words_in_table_cells_break_to_fit() {
    // In a browser this table would scroll sideways inside its box; a
    // painted page cannot, so the word breaks instead.
    let renderer = Renderer::new();
    let word = "x".repeat(200);
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%"><tr><td>{word}</td><td style="background:#00ff00;width:40px;height:20px"></td></tr></table></body>"#
    );
    let page = renderer.render_all(22, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
    assert_eq!(
        pixel(&page, 385, 10)[..3],
        [0, 255, 0],
        "the last column shows"
    );
}

#[test]
fn emoji_ask_for_a_colour_font() {
    let html = r#"<p title="📦">ℹ️ Run 📦 ⚙ 2 #1 👍🏽 🇩🇪</p><style>.x{content:"📦"}</style>"#;
    let out = color_emoji(html);
    let wrapped = |e: &str| out.contains(&format!("{EMOJI_FONTS}\">{e}</span>"));
    assert!(wrapped("ℹ️"), "a symbol with U+FE0F: {out}");
    assert!(wrapped("📦"));
    assert!(wrapped("👍🏽"), "with its skin tone");
    assert!(wrapped("🇩🇪"), "a flag stays whole");
    assert!(
        out.contains(" ⚙ 2 #1 "),
        "plain symbols and digits stay text"
    );
    assert!(out.starts_with(r#"<p title="📦">"#), "attributes untouched");
    assert!(
        out.ends_with(r#"<style>.x{content:"📦"}</style>"#),
        "styles untouched"
    );
}

#[tokio::test]
async fn body_margin_attributes_win_over_our_defaults() {
    // Old newsletters drop the page margin with attributes; our 16px
    // default must not put it back.
    let renderer = Renderer::new();
    let html = r#"<body leftmargin="0" topmargin="0"><div style="background:#00ff00;height:20px"></div></body>"#;
    let page = renderer
        .render_all(13, html.into(), opts(false))
        .await
        .unwrap();
    assert_eq!(
        pixel(&page, 2, 2)[..3],
        [0, 255, 0],
        "no margin at the top left"
    );
}

#[tokio::test]
async fn columns_a_mobile_layout_turns_into_blocks_stack() {
    // Responsive emails make cells blocks on narrow screens; Blitz drew
    // such cells at no height, so their content (here the two coloured
    // columns, in a real email all of it) went missing.
    let renderer = Renderer::new();
    let cell = |bg: &str| {
        format!(
            r#"<td width="50%" style="display:block;width:100%;height:30px;background:{bg}"></td>"#
        )
    };
    let html = format!(
        r#"<body style="margin:0"><table width="100%"><tr><td><table width="640" style="width:100%"><tr>{}{}</tr></table></td></tr></table></body>"#,
        cell("#00ff00"),
        cell("#ff0000")
    );
    let page = renderer.render_all(19, html, opts(false)).await.unwrap();
    let column = |rgb: [u8; 3]| (0..page.height).find(|&y| pixel(&page, 200, y)[..3] == rgb);
    let (Some(green), Some(red)) = (column([0, 255, 0]), column([255, 0, 0])) else {
        panic!("both columns are drawn");
    };
    assert!(red >= green + 25, "stacked: green at {green}, red at {red}");
}

#[tokio::test]
async fn stacked_collapsed_tables_keep_only_their_own_lines() {
    // A collapsed table with one red line on top: once stacked (a row
    // of block cells), every row got that line.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse">
        <tr><td style="border-top:2px solid #ff0000;height:30px"></td></tr>
        <tr><td style="display:block;height:30px"></td><td style="display:block;height:30px"></td></tr>
        <tr><td style="height:30px"></td></tr>
        <tr><td style="height:30px"></td></tr></table></body>"#;
    let page = renderer
        .render_all(20, html.into(), opts(false))
        .await
        .unwrap();
    let red = (0..page.height)
        .filter(|&y| {
            let p = pixel(&page, 200, y);
            p[0] > 200 && p[1] < 80 && p[2] < 80
        })
        .count();
    assert!((1..=4).contains(&red), "one line, {red} red rows");
}

#[tokio::test]
async fn stacked_rows_grow_with_their_content() {
    // Mobile rules give rows a small height, which in a table only sets
    // the least: once stacked, a 40px green box spilled over the red
    // row under it.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><style>tr{height:10px !important}</style>
        <table width="100%"><tr><td style="display:block"><div style="height:40px;background:#00ff00"></div></td><td style="display:block"></td></tr>
        <tr><td><div style="height:20px;background:#ff0000"></div></td></tr></table></body>"#;
    let page = renderer
        .render_all(21, html.into(), opts(false))
        .await
        .unwrap();
    let green = (0..page.height)
        .filter(|&y| pixel(&page, 200, y)[..3] == [0, 255, 0])
        .count();
    assert!(green >= 38, "the green box shows whole: {green} rows");
}

#[tokio::test]
async fn a_block_cell_beside_cells_keeps_its_column() {
    // As in a browser (Jira's logo cell): one block cell next to a real
    // cell stays beside it, rather than stacking under it.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><table width="100%" cellspacing="0" cellpadding="0"><tr>
        <td><div style="height:30px;background:#ff0000"></div></td>
        <td style="display:block;width:100px"><div style="height:30px;background:#00ff00"></div></td>
        </tr></table></body>"#;
    let page = renderer
        .render_all(22, html.into(), opts(false))
        .await
        .unwrap();
    assert_eq!(
        pixel(&page, 100, 10)[..3],
        [255, 0, 0],
        "text cell on the left"
    );
    assert_eq!(
        pixel(&page, 350, 10)[..3],
        [0, 255, 0],
        "block cell beside it"
    );
}

#[tokio::test]
async fn padding_gives_way_when_that_makes_a_table_fit() {
    // Five unbreakable 64px boxes with 12px padding a side need 440px
    // in a 400px pane; with the padding cut they fit.
    let renderer = Renderer::new();
    let cell = r#"<td style="padding:8px 12px"><div style="width:64px;height:10px"></div></td>"#;
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse"><tr>{}</tr></table></body>"#,
        cell.repeat(5)
    );
    let page = renderer.render_all(17, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "fits the pane");
}

#[tokio::test]
async fn tables_padding_cannot_fit_are_left_alone() {
    // Five 90px boxes need 450px even with no padding: the table keeps
    // its padding and scrolls sideways, as before.
    let renderer = Renderer::new();
    let cell = r#"<td style="padding:8px 12px"><div style="width:90px;height:10px"></div></td>"#;
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%;border-collapse:collapse"><tr>{}</tr></table></body>"#,
        cell.repeat(5)
    );
    let page = renderer.render_all(18, html, opts(false)).await.unwrap();
    assert!(page.width >= 5 * (90 + 24), "padding kept: {}", page.width);
}

#[tokio::test]
async fn bullets_of_right_to_left_lists_are_on_the_right() {
    // Only the bullet is green (it takes the item's colour; the text is
    // black). Blitz would draw it left of the item, off the page.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><ul dir="rtl" style="margin:0;font-size:40px"><li style="color:#00ff00"><span style="color:#000000">نص</span></li></ul></body>"#;
    let page = renderer
        .render_all(16, html.into(), opts(false))
        .await
        .unwrap();
    let green = |x: u32, y: u32| {
        let p = pixel(&page, x, y);
        p[1] > 200 && p[0] < 100 && p[2] < 100
    };
    let found: Vec<u32> = (0..page.height)
        .flat_map(|y| (0..page.width).filter(move |&x| green(x, y)))
        .collect();
    assert!(!found.is_empty(), "the bullet is drawn");
    assert!(
        found.iter().all(|&x| x > page.width / 2),
        "on the right-hand side"
    );
}

#[tokio::test]
async fn xhtml_templates_are_parsed_as_html() {
    // Many email templates carry an XHTML doctype but unclosed <br>s.
    // Parsed as XML, lines after a <br> go missing: the page must come
    // out the same as without the doctype.
    let renderer = Renderer::new();
    let body =
        r#"<body style="margin:0"><div>&copy;one<br>two<br>three</div><br>four</body></html>"#;
    let xhtml = format!(
        r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd"><html xmlns="http://www.w3.org/1999/xhtml">{body}"#
    );
    let plain = format!("<html>{body}");
    let xhtml = renderer.render_all(14, xhtml, opts(false)).await.unwrap();
    let plain = renderer.render_all(15, plain, opts(false)).await.unwrap();
    assert_eq!(xhtml.height, plain.height, "every line is there");
}

#[tokio::test]
async fn columns_asking_too_much_shrink_to_fit() {
    // Cells asking for 80px each make this table wider than its box; a
    // browser would scroll it inside the wrapper. Here the asked widths
    // give way, so it fits instead of running past its card.
    let renderer = Renderer::new();
    let th = r#"<th style="width:80px;padding:10px 12px">Count</th>"#.repeat(5);
    let td = r#"<td style="padding:10px 12px">1</td>"#.repeat(5);
    let html = format!(
        r#"<body style="margin:0"><div style="overflow-x:auto"><table style="width:100%;border-collapse:collapse"><tr><th>Operator group</th>{th}</tr><tr><td>DPRegressionOperator</td>{td}</tr></table></div></body>"#
    );
    let page = renderer.render_all(12, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
    assert!(
        page.tiles.iter().all(|t| !t.wide),
        "nothing scrolls sideways"
    );
}

#[tokio::test]
async fn percentage_columns_fit_their_table() {
    // Four 25% cells with padding fill the table exactly, as in browsers.
    let renderer = Renderer::new();
    let cell = |bg: &str| {
        format!(r#"<td style="width:25%;padding:8px 12px;background:{bg};height:30px"></td>"#)
    };
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%;table-layout:fixed;border-collapse:collapse"><tr>{}{}{}{}</tr></table></body>"#,
        cell("#ffffff"),
        cell("#ffffff"),
        cell("#ffffff"),
        cell("#00ff00")
    );
    let page = renderer.render_all(11, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
    assert_eq!(
        pixel(&page, 395, 15)[..3],
        [0, 255, 0],
        "last column reaches the edge"
    );
    assert_ne!(pixel(&page, 290, 15)[..3], [0, 255, 0], "and starts at 75%");
}

#[tokio::test]
async fn columns_grow_to_fit_unbreakable_text() {
    // A browser widens the 100px column to fit the nowrap text; the
    // green cell must start after it rather than cover it.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><table style="border-collapse:collapse">
        <tr><th style="width:100px;padding:0">Query</th><th>Value</th></tr>
        <tr><td style="white-space:nowrap;padding:0;height:40px">MMMMMMMMMMMMMMMMMMMM</td>
        <td style="background:#00ff00;width:50px"></td></tr></table></body>"#;
    let page = renderer
        .render_all(9, html.into(), opts(false))
        .await
        .unwrap();
    let green = |x| pixel(&page, x, 50)[..3] == [0, 255, 0];
    assert!(!green(150), "text column was not widened");
    assert!((150..page.width).any(green), "value cell is still painted");
}

#[tokio::test]
async fn long_pages_are_painted_to_the_bottom() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><div style="height:30000px;background:#ffffff"></div>
        <div style="height:200px;background:#00ff00"></div></body>"#;
    let page = renderer
        .render_all(4, html.into(), opts(false))
        .await
        .unwrap();
    assert!(!page.truncated);
    assert!(page.height >= 30_200, "full height, got {}", page.height);
    assert!(page.tiles.len() > 7, "painted in strips");
    let green = pixel(&page, 100, 30_100);
    assert!(
        green[1] > 200 && green[0] < 50,
        "content at the very bottom is painted: {green:?}"
    );
}

/// Every strip of a page.
fn all(page: &Page) -> Vec<usize> {
    (0..page.places.len()).collect()
}

#[tokio::test]
async fn long_pages_are_painted_where_they_are_read() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><div style="height:30000px;background:#ffffff"></div>
        <div style="height:200px;background:#00ff00"></div></body>"#;
    let page = renderer.render(6, html.into(), opts(false)).await.unwrap();
    let painted: u32 = page.tiles.iter().map(|t| t.height).sum();
    assert_eq!(painted, FIRST_ROWS, "a screen or so is painted");
    let height: u32 = page.places.iter().map(|p| p.height).sum();
    assert_eq!(height, page.height, "the places fill the page");
    // The end, then the middle: as the scrollbar is dragged.
    let last = page.places.len() - 1;
    let strips = renderer
        .paint(6, page.generation, vec![last, 7])
        .await
        .unwrap();
    let (numbers, strips): (Vec<_>, Vec<_>) = strips.tiles.into_iter().unzip();
    assert_eq!(numbers, [last, 7]);
    let end = &strips[0];
    assert_eq!(end.height, page.places[last].height);
    let at = ((end.height - 50) * end.width * 4) as usize;
    assert_eq!(end.pixels[at..at + 3], [0, 255, 0], "its own content");
    assert!(strips[1].pixels.iter().all(|&b| b == 255));
    // Painted on its own or with the rest, a strip is the same.
    let whole = renderer
        .render_all(7, html.into(), opts(false))
        .await
        .unwrap();
    assert!(whole.tiles[last].pixels == end.pixels);
    // A strip that is not there is left out.
    let none = renderer.paint(6, page.generation, vec![999]).await.unwrap();
    assert!(none.tiles.is_empty());
    // A render replaced by a newer one is not painted on.
    let again = renderer.render(6, html.into(), opts(false)).await.unwrap();
    assert!(again.generation > page.generation);
    assert_eq!(
        renderer
            .paint(6, page.generation, vec![7])
            .await
            .unwrap_err(),
        CANCELLED
    );
}

#[tokio::test]
async fn a_strip_painted_after_selecting_shows_the_selection() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><p style="margin:0">first</p>
        <div style="height:9000px"></div><p style="margin:0">last words</p></body>"#;
    let page = renderer.render(6, html.into(), opts(false)).await.unwrap();
    let last = page.places.len() - 1;
    let before = renderer.paint(6, page.generation, vec![last]).await;
    let bottom = page.height as f32;
    let selection = renderer
        .select(
            6,
            page.generation,
            Some(((1.0, 5.0), (300.0, bottom - 5.0))),
            Unit::Character,
            vec![0],
        )
        .await
        .unwrap();
    assert!(selection.text.is_some_and(|t| t.contains("last words")));
    assert!(
        selection.patches.iter().all(|p| p.strip == 0),
        "only strips the reader has are repainted"
    );
    let after = renderer.paint(6, page.generation, vec![last]).await;
    assert!(
        before.unwrap().tiles[0].1.pixels != after.unwrap().tiles[0].1.pixels,
        "highlighted"
    );
}

#[tokio::test]
async fn pages_not_in_use_are_let_go_of() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><div style="height:9000px"></div></body>"#;
    let mut pages = Vec::new();
    for key in 1..=3 {
        pages.push(
            renderer
                .render(key, html.into(), opts(false))
                .await
                .unwrap(),
        );
    }
    let paint = |key: usize| renderer.paint(key as u64, pages[key - 1].generation, vec![4]);
    // 1 is on screen, 2 was read before it, 3 is not needed any more.
    renderer.retain([1]);
    renderer.hold([1, 2]);
    assert!(paint(1).await.is_ok());
    renderer.retain([1, 2, 3]);
    assert!(paint(2).await.is_ok());
    assert_eq!(paint(3).await.unwrap_err(), EVICTED);
}

#[tokio::test]
async fn many_long_pages_on_screen_all_finish() {
    let renderer = Renderer::new();
    let keys: Vec<u64> = (100..108).collect();
    renderer.retain(keys.clone());
    let html = r#"<body style="margin:0"><div style="height:9000px"></div></body>"#;
    let mut pages = Vec::new();
    for &key in &keys {
        pages.push(
            renderer
                .render(key, html.into(), opts(false))
                .await
                .unwrap(),
        );
    }
    assert!(pages.len() > KEEP_DOCUMENTS);
    for page in pages {
        let strips = renderer.paint(page.key, page.generation, vec![4]).await;
        assert!(strips.is_ok(), "page {} was evicted", page.key);
    }
}

#[tokio::test]
async fn a_page_rendered_whole_is_finished_off_screen() {
    let renderer = Renderer::new();
    renderer.retain([1]);
    let html = r#"<body style="margin:0"><div style="height:9000px"></div></body>"#;
    let page = renderer.render_all(99, html.into(), opts(false)).await;
    assert!(
        page.as_ref().is_ok_and(|p| p.tiles.len() == p.places.len()),
        "{page:?}"
    );
    // Only while it runs: afterwards the key is off screen again.
    assert_eq!(
        renderer
            .render(99, html.into(), opts(false))
            .await
            .unwrap_err(),
        CANCELLED
    );
}

#[tokio::test]
async fn messages_no_longer_shown_are_not_rendered() {
    let renderer = Renderer::new();
    renderer.retain([1]);
    let gone = renderer.render(2, "<p>old</p>".into(), opts(false));
    let shown = renderer.render(1, "<p>new</p>".into(), opts(false));
    let (gone, shown) = tokio::join!(gone, shown);
    assert_eq!(gone.unwrap_err(), CANCELLED);
    assert!(shown.is_ok());
    assert_eq!(renderer.paint(2, 1, vec![0]).await.unwrap_err(), CANCELLED);
}

#[tokio::test]
async fn scroll_areas_are_expanded() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0">
        <div style="height:100px;overflow:auto"><div style="height:500px"></div>
          <div style="height:100px;background:#00ff00"></div></div>
        <div style="max-height:0;overflow:hidden">preheader</div></body>"#;
    let page = renderer
        .render_all(5, html.into(), opts(false))
        .await
        .unwrap();
    assert!(
        page.height >= 600,
        "scroll box grew to its content, got {}",
        page.height
    );
    let green = pixel(&page, 100, 550);
    assert!(
        green[1] > 200 && green[0] < 50,
        "hidden part of the scroll box is painted: {green:?}"
    );
    assert!(
        page.height < 640,
        "overflow:hidden preheader stays hidden, got {}",
        page.height
    );
}

#[tokio::test]
async fn remote_images_are_blocked_by_default() {
    let renderer = Renderer::new();
    let html = r#"<img src="https://tracker.invalid/pixel.gif" width="1" height="1">
                  <img src="https://cdn.invalid/logo.png">"#;
    let page = renderer
        .render_all(1, html.into(), opts(false))
        .await
        .unwrap();
    // The pixel is a tracker: reported, not offered for loading.
    assert_eq!(page.blocked, 1);
    assert_eq!(page.trackers, ["tracker.invalid"]);
}

#[test]
fn inlines_cid_images() {
    let html = r#"<img src="cid:logo@x">"#;
    let out = inline_cid_images(
        html,
        &[("<logo@x>".into(), "image/png".into(), vec![1, 2, 3])],
    );
    assert_eq!(out, r#"<img src="data:image/png;base64,AQID">"#);
}

#[tokio::test]
async fn inline_flex_titles_wrap_within_the_pane() {
    // Jira sets its issue title link `display: inline-flex`; Blitz kept it
    // on one line, as wide as the words, and the page scrolled sideways.
    let renderer = Renderer::new();
    let title = "word ".repeat(40);
    let html = format!(
        r#"<body style="margin:0"><div><a href="https://example.com" style="display:inline-flex;font-size:20px">{title}</a></div></body>"#
    );
    let page = renderer.render_all(30, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "the title wraps");
}

#[tokio::test(flavor = "multi_thread")]
async fn identifiers_in_tables_too_wide_wrap_at_their_punctuation() {
    // Two 30-character identifiers in monospace need about 580px; they
    // wrap at their `_` and `.`, and copied text has them whole.
    let renderer = Renderer::new();
    let cell = |text: &str| format!(r#"<td style="font:16px monospace">{text}</td>"#);
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%"><tr>{}{}</tr></table></body>"#,
        cell("release_functional_gke.config"),
        cell("tpcds001tb_parquet_decimal.v2")
    );
    let page = renderer.render_all(31, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
    let selection = renderer
        .select(
            31,
            page.generation,
            Some(((2.0, 8.0), (300.0, 30.0))),
            Unit::Character,
            all(&page),
        )
        .await
        .unwrap();
    let text = selection.text.expect("text is selected");
    assert!(text.contains("release_functional_gke.config"), "{text:?}");
    assert!(!text.contains(tables::BREAK), "{text:?}");
}

#[tokio::test]
async fn commit_hashes_in_tables_too_wide_break() {
    // 40 hex digits have nowhere to break; in a table that cannot fit
    // otherwise they break anywhere.
    let renderer = Renderer::new();
    let hash = "97f701ddb82c09f0dc7e90707d6b8489d0d8c252";
    let html = format!(
        r#"<body style="margin:0"><table style="width:100%"><tr><td style="font:16px monospace">{hash}</td><td style="font:16px monospace">{hash}</td></tr></table></body>"#
    );
    let page = renderer.render_all(32, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
}

#[tokio::test(flavor = "multi_thread")]
async fn text_cut_short_by_its_box_ends_in_an_ellipsis() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><span style="display:inline-block;width:150px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">Quarterly_financial_report_final_version.xlsx</span></body>"#;
    let page = renderer
        .render_all(33, html.into(), opts(false))
        .await
        .unwrap();
    let selection = renderer
        .select(
            33,
            page.generation,
            Some(((2.0, 9.0), (148.0, 10.0))),
            Unit::Character,
            all(&page),
        )
        .await
        .unwrap();
    let text = selection.text.expect("text is selected");
    assert!(text.trim_end().ends_with('…'), "{text:?}");
    assert!(text.starts_with("Quarterly_fin"), "{text:?}");
}

#[test]
fn identifiers_get_places_to_break_after_their_punctuation() {
    let b = tables::BREAK;
    assert_eq!(
        tables::with_break_points("see release_functional_gke", 12, false).as_deref(),
        Some(format!("see release_{b}functional_{b}gke").as_str())
    );
    assert_eq!(
        tables::with_break_points("manual__2026", 12, false).as_deref(),
        Some(format!("manual__{b}2026").as_str()),
        "once after a run"
    );
    assert_eq!(
        tables::with_break_points("59.279 a_b", 12, false),
        None,
        "short words stay"
    );
    assert_eq!(
        tables::with_break_points("-6.615580883130165E9", 12, false),
        None,
        "nor numbers"
    );
    assert_eq!(
        tables::with_break_points("trailing_ dot.", 3, false),
        None,
        "not at a word's end"
    );
    assert_eq!(
        tables::with_break_points("DPRegressionOperator", 12, true).as_deref(),
        Some(format!("DP{b}Regression{b}Operator").as_str()),
        "camelCase, when asked"
    );
    assert_eq!(
        tables::with_break_points("DPRegressionOperator", 12, false),
        None
    );
}

#[tokio::test]
async fn blocked_images_darken_with_the_page() {
    // A remote image not loaded showed the white page under it, as a
    // bright box in dark mode.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0;background:#ffffff">
        <img src="https://example.com/logo.png" style="display:block;width:60px;height:60px"></body>"#;
    let options = Options {
        dark: true,
        ..opts(false)
    };
    let page = renderer.render_all(34, html.into(), options).await.unwrap();
    let spot = pixel(&page, 30, 30);
    assert!(
        spot[0] < 60 && spot[1] < 60 && spot[2] < 60,
        "dark, got {spot:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ellipsis_also_ends_text_in_inline_elements_and_rtl() {
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><div style="width:150px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">Shared by <b>Quarterly</b> <a href="https://example.com">financial_report_final.xlsx</a></div></body>"#;
    let page = renderer
        .render_all(90, html.into(), opts(false))
        .await
        .unwrap();
    let text = renderer
        .select(
            90,
            page.generation,
            Some(((2.0, 9.0), (148.0, 10.0))),
            Unit::Character,
            all(&page),
        )
        .await
        .unwrap()
        .text
        .expect("text is selected");
    assert!(text.trim_end().ends_with('…'), "{text:?}");
    assert!(text.starts_with("Shared by Q"), "{text:?}");
    assert!(!text.contains("financial"), "the end is cut: {text:?}");

    let html = r#"<body style="margin:0"><div dir="rtl" style="width:150px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">مرحبا بكم في التقرير الفصلي الأخير للشركة</div></body>"#;
    let page = renderer
        .render_all(91, html.into(), opts(false))
        .await
        .unwrap();
    let text = renderer
        // From its start on the right to past its end on the left.
        .select(
            91,
            page.generation,
            Some(((149.0, 9.0), (0.5, 10.0))),
            Unit::Character,
            all(&page),
        )
        .await
        .unwrap()
        .text
        .expect("text is selected");
    assert!(text.contains('…'), "{text:?}");
    assert!(!text.contains("للشركة"), "the end is cut: {text:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn shrunk_column_widths_keep_room_for_their_content() {
    // Six columns asking for 300px with a letter in each and six asking
    // for 60px with a word, in a box much narrower: the narrow ones may
    // not shrink past their word.
    let renderer = Renderer::new();
    let wide = r#"<td style="width:300px">a</td>"#.repeat(6);
    let narrow = r#"<td style="width:60px;background:#00ff00">Pending</td>"#.repeat(6);
    let html = format!(
        r#"<body style="margin:0;font-size:12px;line-height:16px"><div style="width:400px"><table style="width:100%" cellspacing="0" cellpadding="0"><tr>{wide}{narrow}</tr></table></div></body>"#
    );
    let page = renderer.render_all(92, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
    let green = (0..page.height)
        .filter(|&y| pixel(&page, 395, y)[..3] == [0, 255, 0])
        .count();
    assert!(green <= 20, "each word on one line: {green}px tall");
}

#[tokio::test(flavor = "multi_thread")]
async fn words_a_little_too_wide_for_their_cell_stay_whole() {
    // "Triggered" is wider than the room for text in its 22% column but
    // fits within its padding and the next cell's: its row is as tall as
    // with a short word, whatever the font.
    let renderer = Renderer::new();
    let row = |label: &str| {
        format!(
            r#"<body style="margin:0"><table style="width:400px;table-layout:fixed;background:#00ff00" cellspacing="0"><tr><td style="width:22%;padding:12px 30px 12px 4px;font-weight:bold;font-size:13px;line-height:16px">{label}</td><td style="padding:12px 4px 12px 30px;font-size:13px;line-height:16px">x</td></tr></table></body>"#
        )
    };
    let green = |page: &Page| {
        (0..page.height)
            .filter(|&y| pixel(page, 2, y)[..3] == [0, 255, 0])
            .count()
    };
    let short = renderer
        .render_all(93, row("Trig"), opts(false))
        .await
        .unwrap();
    let long = renderer
        .render_all(96, row("Triggered"), opts(false))
        .await
        .unwrap();
    assert_eq!(green(&long), green(&short), "one line");
}

#[tokio::test(flavor = "multi_thread")]
async fn fixed_width_tables_nested_in_padded_cells_fit() {
    // A 640px card whose row holds a 640px table inside 40px of padding.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><table width="640" style="width:640px" cellspacing="0" cellpadding="0"><tr><td style="padding:40px"><table width="640" style="width:640px" cellspacing="0" cellpadding="0"><tr><td>Footer text that must stay inside the card</td></tr></table></td></tr></table></body>"#;
    let options = Options {
        width: 700,
        ..opts(false)
    };
    let page = renderer.render_all(94, html.into(), options).await.unwrap();
    assert!(page.width <= 700, "{}px wide", page.width);
}

#[tokio::test(flavor = "multi_thread")]
async fn fixes_hold_when_remote_content_is_allowed() {
    // The fixes are made on the layout with the downloads in (here a
    // remote image that never arrives), not before.
    let renderer = Renderer::new();
    let html = r#"<body style="margin:0"><img src="http://127.0.0.1:9/logo.png" width="20" height="20"><table width="640" style="width:640px" cellspacing="0" cellpadding="0"><tr><td style="padding:40px"><table width="640" style="width:640px" cellspacing="0" cellpadding="0"><tr><td>Footer text that must stay inside the card</td></tr></table></td></tr></table></body>"#;
    let options = Options {
        width: 700,
        ..opts(true)
    };
    let page = renderer.render_all(95, html.into(), options).await.unwrap();
    assert!(page.width <= 700, "{}px wide", page.width);
}

#[tokio::test(flavor = "multi_thread")]
async fn text_that_may_not_wrap_wraps_when_its_table_is_too_wide() {
    // A footer like Jira's: lines that may not wrap beside a logo, in a
    // box too narrow for both.
    let renderer = Renderer::new();
    let line = "Get notifications on your phone! Download the app for Android or iOS today.";
    let html = format!(
        r#"<body style="margin:0"><div style="width:300px"><table style="width:100%"><tr><td style="width:94%"><span style="white-space:nowrap">{line}</span></td><td style="width:10%"><div style="width:100px;height:20px;background:#00ff00"></div></td></tr></table></div></body>"#
    );
    let page = renderer.render_all(97, html, opts(false)).await.unwrap();
    assert_eq!(page.width, 400, "no overflow");
    let green = (0..page.width)
        .filter(|&x| (0..page.height).any(|y| pixel(&page, x, y)[..3] == [0, 255, 0]))
        .max()
        .expect("the logo shows");
    assert!(green < 300, "the logo stays in the box: {green}");
}

#[tokio::test(flavor = "multi_thread")]
async fn text_that_may_not_wrap_in_a_scroll_area_stays_on_one_line() {
    // Wide data tables in a scroll area are shown whole, to scroll
    // sideways: their cells keep their lines.
    let renderer = Renderer::new();
    let cells = r#"<td style="white-space:nowrap;padding:4px">a value that stays on one line</td>"#
        .repeat(4);
    let html = format!(
        r#"<body style="margin:0"><div style="overflow-x:auto"><table><tr>{cells}</tr></table></div></body>"#
    );
    let page = renderer.render_all(98, html, opts(false)).await.unwrap();
    assert!(page.width > 400, "shown whole: {}px", page.width);
}

#[test]
fn wbr_elements_become_places_to_break() {
    let b = tables::BREAK;
    assert_eq!(
        html::word_break_opportunities("Flushable<wbr>Hash<WBR/>Aggregate<wbr />Exec"),
        format!("Flushable{b}Hash{b}Aggregate{b}Exec")
    );
    assert_eq!(
        html::word_break_opportunities("<wbrx>kept</wbrx>"),
        "<wbrx>kept</wbrx>"
    );
}

#[test]
fn remote_style_sheets_and_fonts_are_taken_out() {
    let html = r#"<head><LINK rel="stylesheet" href="https://fonts.example/css"><link rel=preload href="https://x.example/f.woff2"><style>@import url("https://fonts.example/a.css"); @font-face { font-family: A; src: url(https://fonts.example/a.woff2) } @font-face { font-family: B; src: url(data:font/woff2;base64,AAAA) } p { color: red }</style></head><body><p>Hi <linker>kept</linker></p></body>"#;
    let out = html::without_remote_styles(html);
    assert!(!out.to_ascii_lowercase().contains("<link "), "{out}");
    assert!(!out.contains("@import"), "{out}");
    assert!(!out.contains("a.woff2"), "remote fonts go: {out}");
    assert!(out.contains("font-family: B"), "inlined fonts stay: {out}");
    assert!(out.contains("p { color: red }"), "other rules stay: {out}");
    assert!(out.contains("<linker>kept</linker>"), "only <link>: {out}");
    let google = r#"<style>@import url('https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600&display=swap'); body { margin: 0 }</style>"#;
    assert_eq!(
        html::without_remote_styles(google),
        "<style> body { margin: 0 }</style>",
        "semicolons in the URL"
    );
}

#[test]
fn only_image_bytes_count_as_images() {
    assert!(net::looks_like_an_image(b"\x89PNG\r\n\x1a\n...."));
    assert!(net::looks_like_an_image(b"\xff\xd8\xff\xe0...."));
    assert!(net::looks_like_an_image(b"GIF89a...."));
    assert!(net::looks_like_an_image(b"RIFF\0\0\0\0WEBPVP8 "));
    assert!(net::looks_like_an_image(
        b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>"
    ));
    assert!(!net::looks_like_an_image(b"@font-face { font-family: A }"));
    assert!(!net::looks_like_an_image(b"wOF2\0\x01\0\0"), "a font");
    assert!(!net::looks_like_an_image(
        b"<html><body>tracker</body></html>"
    ));
}

/// With remote images allowed, a tracking pixel is still never requested,
/// and the page says whose it was.
#[tokio::test(flavor = "multi_thread")]
async fn tracking_pixels_stay_blocked_with_images_allowed() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            counted.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    let html = format!(
        "<p>Hello</p><img src=\"http://127.0.0.1:{port}/track/open?u=7&amp;c=1\" width=\"1\" height=\"1\">"
    );
    let page = Renderer::new()
        .render(1, html, opts(true))
        .await
        .expect("renders");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0, "the pixel was requested");
    assert_eq!(page.trackers, ["127.0.0.1"]);
    assert_eq!(page.blocked, 0, "trackers are not offered for loading");
}

#[test]
fn pages_for_a_browser_load_nothing_unasked() {
    let html = r#"<!DOCTYPE html><html><head><link rel="stylesheet" href="https://x.example/s.css"></head><body><img src="https://t.example.com/open.gif" width="1" height="1"><img src="https://cdn.example.com/hero.jpg"><script>alert(1)</script></body></html>"#;
    let page = for_browser(html, false);
    assert!(
        page.starts_with(
            "<!DOCTYPE html><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\""
        ),
        "{page}"
    );
    assert!(page.contains("default-src 'none'; img-src data:;"));
    assert!(!page.contains("open.gif"), "the tracking pixel is gone");
    assert!(!page.contains("s.css"), "the remote style sheet is gone");
    assert!(
        page.contains("hero.jpg"),
        "other images stay (the policy blocks them)"
    );
    assert!(for_browser(html, true).contains("img-src data: https: http:;"));
    assert!(for_browser("<p>hi</p>", false).starts_with("<meta charset"));
}

/// The laid-out document of `html` at `width` CSS pixels, after the fixes.
fn laid_out(html: &str, width: u32) -> BaseDocument {
    let options = Options {
        width,
        ..opts(false)
    };
    finish(start(
        html,
        options,
        &tokio::runtime::Handle::current(),
        true,
    ))
    .0
}

fn width_of(doc: &BaseDocument, id: &str) -> f32 {
    let node = doc.get_element_by_id(id).expect("element");
    doc.get_node(node).unwrap().final_layout().size.width
}

#[tokio::test]
async fn collapsed_details_are_shown_open() {
    let doc = laid_out(
        "<details><summary>Repro</summary><pre id=script>SELECT 1;</pre></details>",
        400,
    );
    let script = doc.get_element_by_id("script").unwrap();
    assert!(doc.get_node(script).unwrap().final_layout().size.height > 0.0);
}

#[tokio::test]
async fn a_break_word_column_keeps_its_words_beside_long_names() {
    // A test report: commands that may break words, beside a run's name
    // and a description.
    let command = "fuzzer_test --seed=12 --steps=1 --enable_complex_types=true \
                   --enable_decimal_type=true --only=array_sort";
    let html = format!(
        "<style>.sig{{word-break:break-word}} td{{padding:4px}}</style>\
         <table style='width:100%'><tr>\
         <td>BUG</td>\
         <td id=command><div class=sig>{command}</div></td>\
         <td>targeted:array_sort_desc_null_result/261209144</td>\
         <td>array_sort requires constant arguments but its signatures do not say so</td>\
         </tr></table>"
    );
    let doc = laid_out(&html, 600);
    // A browser keeps "--enable_complex_types=true" whole (about 190px of
    // the default font); Blitz alone left the column a few letters wide.
    let command = width_of(&doc, "command");
    assert!(command > 150.0, "the command column is {command}px");
}

#[tokio::test]
async fn columns_of_a_pasted_spreadsheet_grow_to_their_text() {
    // Excel's HTML: widths in points on `<col>`s, cells that do not wrap.
    // A font wider than the one it was made with leaves the dates too
    // long for their column; a browser widens it instead of letting them
    // run into the next one.
    let html = "<table width=434 style='border-collapse:collapse;width:327pt'>\
        <colgroup><col width=40 style='width:30pt'><col width=60 style='width:45pt'>\
        <col width=90 style='width:68pt'></colgroup>\
        <tr><td>1</td><td id=date style='white-space:nowrap'>03 September 2027</td>\
        <td>Global wellness</td></tr></table>";
    let doc = laid_out(html, 600);
    let date = width_of(&doc, "date");
    assert!(date > 100.0, "the date column is {date}px");
}

#[tokio::test]
async fn a_cell_taller_than_its_height_grows() {
    // Outlook newsletters fix their text cells' height; a browser lets the
    // text make them taller, and what follows comes after it, not over it.
    let html = r#"<body style="margin:0">
        <table style="width:300px;border-collapse:collapse"><tr>
        <td style="padding:0;height:40px;vertical-align:top">
        <p>one</p><p>two</p><p>three</p><p>four</p><p>five</p></td></tr></table>
        <div style="height:30px;background:#ff0000"></div></body>"#;
    let page = Renderer::new()
        .render_all(1, html.into(), opts(false))
        .await
        .unwrap();
    assert!(page.height > 200, "every paragraph shown: {}", page.height);
    let below = pixel(&page, 10, page.height - 10);
    assert!(below[0] > 200 && below[1] < 50, "the red box comes last");
}

#[tokio::test]
async fn an_empty_spacer_row_keeps_its_height() {
    let html = r#"<body style="margin:0"><table style="width:300px;border-collapse:collapse">
        <tr height="32" style="height:32px"><td style="padding:0"></td></tr>
        <tr><td style="padding:0;height:20px;background:#ff0000"></td></tr></table></body>"#;
    let page = Renderer::new()
        .render_all(1, html.into(), opts(false))
        .await
        .unwrap();
    let spacer = pixel(&page, 10, 20);
    let red = pixel(&page, 10, 42);
    assert!(spacer[1] > 200, "the spacer is empty: {spacer:?}");
    assert!(
        red[0] > 200 && red[1] < 50,
        "the red row follows it: {red:?}"
    );
}

#[tokio::test]
async fn a_fixed_width_card_grows_to_hold_a_wider_table() {
    // A 6.25in card holding a 480pt table in a 30pt-padded cell: in a
    // browser the card grows to 720px; its background stays behind the
    // text.
    let html = r#"<body style="margin:0;background:#00ff00">
        <table style="width:6.25in;background:#ffffff;border-collapse:collapse"><tr>
        <td style="padding:0 30pt"><table style="width:480pt"><tr><td>text</td></tr></table>
        </td></tr></table></body>"#;
    let page = Renderer::new()
        .render_all(
            1,
            html.into(),
            Options {
                width: 900,
                ..opts(false)
            },
        )
        .await
        .unwrap();
    // Inside the card's grown part, not the page's green.
    let inside = pixel(&page, 700, 5);
    assert!(inside[1] > 200 && inside[0] > 200, "card grew: {inside:?}");
}

#[tokio::test]
async fn a_cell_spanning_columns_takes_their_widths() {
    // A 301px cell over two columns that the row below sizes 57px and
    // 244px: the table stays at the 527px it asks for.
    let html = r#"<body style="margin:0"><table width="527" style="border-collapse:collapse">
        <tr><td width="301" colspan="2" style="padding:0;background:#00ff00">a</td>
        <td width="227" style="padding:0;background:#0000ff">b</td></tr>
        <tr><td width="57" style="padding:0">c</td><td width="244" style="padding:0">d</td>
        <td width="227" style="padding:0">e</td></tr></table></body>"#;
    let page = Renderer::new()
        .render_all(
            1,
            html.into(),
            Options {
                width: 900,
                ..opts(false)
            },
        )
        .await
        .unwrap();
    let blue = pixel(&page, 500, 5);
    assert!(
        blue[2] > 200 && blue[1] < 50,
        "the last column ends by 527px: {blue:?}"
    );
    let past = pixel(&page, 600, 5);
    assert!(
        past[2] < 200 || past[1] > 200,
        "nothing past the table: {past:?}"
    );
}

fn left_of(doc: &BaseDocument, id: &str) -> f32 {
    let node = doc.get_element_by_id(id).expect("element");
    doc.get_node(node).unwrap().absolute_position(0.0, 0.0).x
}

#[tokio::test]
async fn center_aligned_tables_are_centred() {
    // A bank statement's layout: `align="center"`, as in a browser.
    let doc = laid_out(
        r#"<table id=t width="600" align="center"><tr><td>Dear customer</td></tr></table>"#,
        1000,
    );
    assert!(
        (left_of(&doc, "t") - 200.0).abs() < 2.0,
        "{}",
        left_of(&doc, "t")
    );
}

#[tokio::test]
async fn fixed_columns_widen_with_their_table() {
    // Slack's notifications: a 546px cell in a full-width table, its
    // content centred in it.
    let doc = laid_out(
        r#"<table width="100%" style="width:100%"><tr><td style="width:546px">
           <div id=c style="max-width:600px;margin:0 auto">Unread</div></td></tr></table>"#,
        1000,
    );
    assert!(
        (left_of(&doc, "c") - 200.0).abs() < 4.0,
        "{}",
        left_of(&doc, "c")
    );
    // Two fixed columns keep their proportions.
    let doc = laid_out(
        r#"<table style="width:600px" cellspacing=0 cellpadding=0><tr>
           <td id=a style="width:100px">a</td><td id=b style="width:200px">b</td></tr></table>"#,
        1000,
    );
    assert!(
        (width_of(&doc, "a") - 200.0).abs() < 2.0,
        "{}",
        width_of(&doc, "a")
    );
    assert!(
        (width_of(&doc, "b") - 400.0).abs() < 2.0,
        "{}",
        width_of(&doc, "b")
    );
}

#[tokio::test]
async fn a_centred_block_cell_is_centred_beside_an_empty_one() {
    // GitHub's mail: an empty cell, then the content in a cell made a
    // centred block.
    let doc = laid_out(
        r#"<table width="100%"><tr><td valign="top"></td>
           <td width="580" style="display:block;max-width:580px;width:580px;margin:0 auto">
           <div id=c style="max-width:580px;margin:0 auto">Security alert digest</div>
           </td></tr></table>"#,
        1000,
    );
    assert!(
        (left_of(&doc, "c") - 210.0).abs() < 8.0,
        "{}",
        left_of(&doc, "c")
    );
}

#[tokio::test]
async fn a_table_grows_past_its_height_to_hold_its_text() {
    // Kotak's footer: links in a table of `height: 10px`; what follows
    // was painted over their lower half.
    let doc = laid_out(
        r#"<table width="600"><tr><td style="padding-top:20px">
           <table id=t width="530" cellspacing="0" style="height:10px;font-size:16px">
           <tr><td style="width:177px"><p style="margin:0">Copyright</p></td>
           <td style="width:177px"><p style="margin:0">Disclaimer</p></td></tr></table>
           </td></tr><tr><td id=after>after</td></tr></table>"#,
        800,
    );
    let t = doc.get_element_by_id("t").unwrap();
    let node = doc.get_node(t).unwrap();
    let bottom = node.absolute_position(0.0, 0.0).y + node.final_layout().size.height;
    assert!(
        node.final_layout().size.height >= 16.0,
        "{:?}",
        node.final_layout().size
    );
    let after = doc.get_element_by_id("after").unwrap();
    assert!(doc.get_node(after).unwrap().absolute_position(0.0, 0.0).y >= bottom - 1.0);
}

#[tokio::test]
async fn the_page_colour_is_reported_for_the_room_around_it() {
    let renderer = Renderer::new();
    // Our default paper, with the email's margin taken away.
    let plain = renderer
        .render_all(
            30,
            "<style>body{margin:0!important}</style><p>Hi</p>".into(),
            opts(false),
        )
        .await
        .unwrap();
    assert_eq!(plain.background, [255, 255, 255]);
    // The email's own canvas colour.
    let coloured = renderer
        .render_all(
            31,
            r#"<html style="background:#123456"><body><p>Hi</p></body></html>"#.into(),
            opts(false),
        )
        .await
        .unwrap();
    assert_eq!(coloured.background, [0x12, 0x34, 0x56]);
    assert_eq!(pixel(&coloured, 2, 2)[..3], coloured.background);
    // Dark mode: the darkened paper, as painted.
    let dark = renderer
        .render_all(
            32,
            "<p>Hi</p>".into(),
            Options {
                dark: true,
                ..opts(false)
            },
        )
        .await
        .unwrap();
    assert_eq!(pixel(&dark, 2, 2)[..3], dark.background);
}

#[tokio::test]
async fn a_body_colour_fills_the_page() {
    // Grey around a body with a margin, as in a browser, and reported as
    // the page's colour for the room around it.
    let page = Renderer::new()
        .render_all(
            33,
            r#"<body style="margin:20px;background-color:#F2F2F4"><p>Hi</p></body>"#.into(),
            opts(false),
        )
        .await
        .unwrap();
    assert_eq!(page.background, [0xF2, 0xF2, 0xF4]);
    assert_eq!(pixel(&page, 2, 2)[..3], page.background);
}

#[tokio::test]
async fn an_inline_block_table_wraps_its_text_to_its_box() {
    // Newsletters set a table `display: inline-block`; its text should wrap
    // inside the 300 px cell, not run on one line past the pane.
    let words = "word ".repeat(80);
    let html = format!(
        r#"<body style="margin:0"><table width="300"><tr><td>
           <table style="display:inline-block"><tr><td>{words}</td></tr></table>
           </td></tr></table></body>"#
    );
    let page = renderer_page(html).await;
    assert_eq!(page.width, 400, "no sideways scrolling");
    assert!(page.height > 100, "the text wrapped, got {}", page.height);
}

async fn renderer_page(html: String) -> Page {
    Renderer::new()
        .render_all(40, html, opts(false))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_zero_width_cell_grows_to_hold_its_button() {
    // A people list: avatar, name, and a button in a `width="0"` cell,
    // each built from nested tables without cell spacing. A browser widens
    // the button's cell and narrows the name's; the button stays inside
    // the 300 px card.
    let html = r#"<body style="margin:0"><table cellspacing="0" cellpadding="0" width="300" style="width:300px;max-width:300px"><tr><td style="padding:0 24px">
        <table cellspacing="0" cellpadding="0" width="100%"><tr>
        <td width="48" style="width:48px"><table cellspacing="0" cellpadding="0" width="100%"><tr><td><img width="48" height="48" style="display:inline-block;width:48px;height:48px;background:#ddd"></td></tr></table></td>
        <td style="padding-left:8px"><table cellspacing="0" cellpadding="0" width="100%"><tr><td><table cellspacing="0" cellpadding="0" width="auto"><tr><td>A name</td></tr></table></td></tr></table></td>
        <td width="0" style="width:0px;padding-left:8px"><table cellspacing="0" cellpadding="0" width="100%"><tr><td align="right"><a style="display:inline-block"><table cellspacing="0" cellpadding="0" width="auto" style="border-collapse:separate"><tr><td style="white-space:nowrap;padding:7px 16px;border:1px solid #0000ff">View</td></tr></table></a></td></tr></table></td>
        </tr></table></td></tr></table></body>"#;
    let page = renderer_page(html.into()).await;
    // Nothing blue (the button's border) right of the card.
    let past_card = (300..page.width).any(|x| {
        (0..page.height).any(|y| {
            let p = pixel(&page, x, y);
            p[2] > 150 && p[0] < 100
        })
    });
    assert!(!past_card, "the button ran past the card");
}

#[tokio::test]
async fn a_zero_width_cell_grows_when_every_column_sets_a_width() {
    // As above, but every column sets a width (the name's 120px): the
    // button still stays inside the card.
    let html = r#"<body style="margin:0"><table cellspacing="0" cellpadding="0" width="300" style="width:300px;max-width:300px"><tr><td>
        <table cellspacing="0" cellpadding="0" width="100%"><tr>
        <td width="48"><table cellspacing="0" cellpadding="0" width="100%"><tr><td><img width="48" height="48" style="display:inline-block;width:48px;height:48px;background:#ddd"></td></tr></table></td>
        <td width="120"><table cellspacing="0" cellpadding="0" width="100%"><tr><td>A name</td></tr></table></td>
        <td width="0" style="width:0px"><table cellspacing="0" cellpadding="0" width="100%"><tr><td align="right"><a style="display:inline-block"><table cellspacing="0" cellpadding="0" width="auto" style="border-collapse:separate"><tr><td style="white-space:nowrap;padding:7px 16px;border:1px solid #0000ff">View</td></tr></table></a></td></tr></table></td>
        </tr></table></td></tr></table></body>"#;
    let page = renderer_page(html.into()).await;
    let past_card = (300..page.width).any(|x| {
        (0..page.height).any(|y| {
            let p = pixel(&page, x, y);
            p[2] > 150 && p[0] < 100
        })
    });
    assert!(!past_card, "the button ran past the card");
}

#[test]
fn absurd_lengths_are_cut_down() {
    let html = concat!(
        r#"<style>td{font:“×” 1e9px;width:1e64%;background:url(a/123456789012px.png)}</style>"#,
        r#"<table style="content:'→';width:10222222222222222222220%;margin:0 auto" width=99999999>"#,
        r#"<tr><td style="width:30%">• A 1000000000% rise •</td></tr></table>"#,
        r#"<img src="data:image/png;base64,9999999999px" height="1e40">"#,
    );
    assert_eq!(
        html::sane_lengths(html),
        concat!(
            r#"<style>td{font:“×” 100000px;width:100000%;background:url(a/123456789012px.png)}</style>"#,
            r#"<table style="content:'→';width:100000%;margin:0 auto" width=100000>"#,
            r#"<tr><td style="width:30%">• A 1000000000% rise •</td></tr></table>"#,
            r#"<img src="data:image/png;base64,9999999999px" height="100000">"#,
        )
    );
}

#[tokio::test]
async fn a_table_wider_than_any_number_lays_out() {
    // Found by fuzzing: Blitz's layout overflowed to infinity and tripped
    // an assertion.
    let page =
        renderer_page(r#"<table style="width:1e64%"><tr><td>a</td><td>b</td></tr></table>"#.into())
            .await;
    assert!(page.height > 0);
}

#[tokio::test]
async fn an_absurd_width_behind_a_quoted_bracket_lays_out() {
    // Found by fuzzing: the `>` in the quoted value is not the tag's end,
    // so the width after it is still the table's.
    let digits = "2".repeat(60);
    for html in [
        format!(
            r#"<table style="b<tr><th>Date</th-o:collapse;width:10{digits}%"><tr><th>Date</th><th>What</th></tr></table>"#
        ),
        format!(
            r#"<table style="b-o:collabodyth><th>What</th></tr><tr><td pse;width:10{digits}%"><tr><th>Date</th><th>What</th></tr></table>"#
        ),
        format!(r#"<p don't><table width={digits}><tr><td>a</td></tr></table>"#),
    ] {
        assert!(!html::sane_lengths(&html).contains("222222"), "{html}");
        assert!(renderer_page(html).await.height > 0);
    }
}

#[tokio::test]
async fn the_quote_switch_can_be_clicked() {
    let html = "<body style='margin:0'><div>Passes.</div><div style='margin:10px 0'><a href='postnova:quoted' style='display:inline-block;padding:2px 8px;font-size:10px;line-height:12px'>•••</a></div></body>";
    let renderer = Renderer::new();
    renderer
        .render_all(1, html.into(), opts(false))
        .await
        .unwrap();
    let mut found = false;
    for y in 0..60 {
        found |= renderer.link_at(1, 15.0, y as f32).await.as_deref() == Some(QUOTE_SWITCH);
    }
    assert!(found);
    // Nothing else of the kind.
    let other = "<a href='postnova:other' style='display:block;height:50px'>x</a>";
    renderer
        .render_all(2, other.into(), opts(false))
        .await
        .unwrap();
    assert_eq!(renderer.link_at(2, 12.0, 20.0).await, None);
}

#[tokio::test]
async fn background_colours_in_attributes_are_read_as_a_browser_reads_them() {
    // A bank's newsletter: `bgcolor="#FFF"` came out near black.
    let page = renderer_page(
        r##"<body style="margin:0;background:#000"><table width="100%" cellspacing=0 cellpadding=0>
           <tr><td bgcolor="#FFF" height=40>&nbsp;</td></tr>
           <tr><td bgcolor="red" height=40>&nbsp;</td></tr>
           <tr><td bgcolor="00ff00" height=40>&nbsp;</td></tr></table>"##
            .into(),
    )
    .await;
    assert_eq!(pixel(&page, 20, 20), [255, 255, 255, 255]);
    assert_eq!(pixel(&page, 20, 60), [255, 0, 0, 255]);
    assert_eq!(pixel(&page, 20, 100), [0, 255, 0, 255]);
}

#[tokio::test]
async fn percentage_columns_get_their_share() {
    // Two cards with an empty cell between them as the gap.
    let doc = laid_out(
        r#"<table style="width:400px" cellspacing=0 cellpadding=0><tr>
           <td id=a style="width:49%">Exchange rate locked in</td><td></td>
           <td id=b style="width:49%">Instant reload</td></tr></table>"#,
        1000,
    );
    for id in ["a", "b"] {
        assert!(
            (width_of(&doc, id) - 196.0).abs() < 2.0,
            "{}",
            width_of(&doc, id)
        );
    }
    // A label beside a value in three quarters of the table.
    let doc = laid_out(
        r#"<table style="width:400px" cellspacing=0 cellpadding=0><tr>
           <td id=l>Project</td><td id=v style="width:75%">qa / sparkbench</td></tr></table>"#,
        1000,
    );
    assert!(
        (width_of(&doc, "v") - 300.0).abs() < 2.0,
        "{}",
        width_of(&doc, "v")
    );
    assert!(
        (width_of(&doc, "l") - 100.0).abs() < 2.0,
        "{}",
        width_of(&doc, "l")
    );
}

#[tokio::test]
async fn fonts_few_systems_have_are_not_taken_for_serif() {
    // Without Arial, `'Mulish', Arial` came out in the serif font.
    // Long words in large type, so the fonts' widths tell them apart.
    let doc = laid_out(
        r#"<style>span { display: inline-block; font-size: 40px }</style>
           <span id=a style="font-family:'Mulish', Arial">Hamburgefonts quickly jumping</span><br>
           <span id=s style="font-family:serif">Hamburgefonts quickly jumping</span><br>
           <span id=v style="font-family:Verdana">Hamburgefonts quickly jumping</span><br>
           <span id=g style="font-family:Georgia">Hamburgefonts quickly jumping</span>"#,
        1000,
    );
    let serif = width_of(&doc, "s");
    assert!(
        (width_of(&doc, "a") - serif).abs() > 1.0,
        "Arial is not serif"
    );
    assert!(
        (width_of(&doc, "v") - serif).abs() > 1.0,
        "Verdana is not serif"
    );
    assert!((width_of(&doc, "g") - serif).abs() < 1.0, "Georgia is");
}
