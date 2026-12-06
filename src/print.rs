// SPDX-License-Identifier: GPL-3.0-only

//! Printing and saving a message as PDF: the reader's renderer draws it
//! (with a header naming sender, recipients, date and subject), and the
//! drawing is cut into A4 pages, between lines of text where it can be,
//! each page a JPEG image in a small PDF written here. Text in the PDF is
//! a picture: it prints as shown, but cannot be selected.

use mail_core::models::{Address, MessageBody, MessageSummary};

/// Width the message is laid out at for printing, in CSS pixels, and
/// the scale it is drawn at (sharp enough on paper).
pub const PRINT_WIDTH: u32 = 720;
pub const PRINT_SCALE: f32 = 2.0;

/// A4 in PDF points, and the margin around the page's image.
const PAGE_W: f32 = 595.0;
const PAGE_H: f32 = 842.0;
const MARGIN: f32 = 36.0;
/// How far up from a page's natural end a cut may move to fall between
/// lines rather than through one: this share of a page.
const CUT_SEARCH: f32 = 0.15;

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn addresses(list: &[Address]) -> String {
    list.iter()
        .map(|a| match a.name.as_deref().filter(|n| !n.is_empty()) {
            Some(name) => format!("{name} <{}>", a.email),
            None => a.email.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The page to print: a header (From, To, Cc, Date, Subject), then the
/// message as HTML, or its text when it has no HTML.
pub fn page_html(m: &MessageSummary, body: &MessageBody) -> String {
    let row = |label: String, value: String| {
        if value.is_empty() {
            String::new()
        } else {
            format!(
                "<tr><td style=\"color:#666;padding:1px 12px 1px 0;vertical-align:top;white-space:nowrap\">{}</td><td style=\"padding:1px 0\">{}</td></tr>",
                escape(&label),
                escape(&value)
            )
        }
    };
    let date = m
        .date
        .with_timezone(&chrono::Local)
        .format("%A %-d %B %Y, %H:%M")
        .to_string();
    let header = format!(
        "<div style=\"font:14px sans-serif;color:#222;margin:0 0 16px\">\
         <div style=\"font-size:20px;font-weight:bold;margin:0 0 8px\">{}</div>\
         <table style=\"border-collapse:collapse;font:13px sans-serif\">{}{}{}{}</table>\
         <hr style=\"border:0;border-top:1px solid #ccc;margin:12px 0 0\"></div>",
        escape(&m.subject),
        row(
            crate::fl!("print-from"),
            addresses(std::slice::from_ref(&m.from))
        ),
        row(crate::fl!("print-to"), addresses(&m.to)),
        row(crate::fl!("print-cc"), addresses(&m.cc)),
        row(crate::fl!("print-date"), date),
    );
    let content = match &body.html {
        Some(html) => mail_render::inline_cid_images(html, &body.inline_images),
        None => format!(
            "<div style=\"font:14px sans-serif;white-space:pre-wrap;overflow-wrap:anywhere\">{}</div>",
            escape(&body.text)
        ),
    };
    format!("{header}{content}")
}

/// The rendered page as one RGB image: wide strips (content that scrolls
/// sideways in the reader) are scaled down to the page's width.
fn flatten(page: &mail_render::Page) -> image::RgbImage {
    let width = page
        .tiles
        .iter()
        .filter(|t| !t.wide)
        .map(|t| t.width)
        .next()
        .unwrap_or(page.width)
        .max(1);
    let mut parts = Vec::new();
    for strip in &page.tiles {
        let Some(rgba) =
            image::RgbaImage::from_raw(strip.width, strip.height, strip.pixels.to_vec())
        else {
            continue;
        };
        let rgba = if strip.width == width {
            rgba
        } else {
            let height = (strip.height as f32 * width as f32 / strip.width as f32).round() as u32;
            image::imageops::resize(
                &rgba,
                width,
                height.max(1),
                image::imageops::FilterType::Triangle,
            )
        };
        parts.push(rgba);
    }
    let height: u32 = parts.iter().map(|p| p.height()).sum::<u32>().max(1);
    let mut out = image::RgbImage::from_pixel(width, height, image::Rgb([255, 255, 255]));
    let mut y = 0;
    for part in parts {
        for (x, py, p) in part.enumerate_pixels() {
            // Over white, as on paper.
            let a = u32::from(p[3]);
            let over = |c: u8| ((u32::from(c) * a + 255 * (255 - a)) / 255) as u8;
            out.put_pixel(x, y + py, image::Rgb([over(p[0]), over(p[1]), over(p[2])]));
        }
        y += part.height();
    }
    out
}

/// Where pages end: each at most `page_height` rows, moved up to a row
/// of one colour (between lines of text) when there is one close by.
fn cuts(img: &image::RgbImage, page_height: u32) -> Vec<u32> {
    let plain = |y: u32| {
        let first = img.get_pixel(0, y);
        (0..img.width()).all(|x| img.get_pixel(x, y) == first)
    };
    let mut ends = Vec::new();
    let mut top = 0;
    while top + page_height < img.height() {
        let natural = top + page_height;
        let lowest = natural - (page_height as f32 * CUT_SEARCH) as u32;
        let end = (lowest..natural)
            .rev()
            .find(|&y| plain(y))
            .unwrap_or(natural);
        ends.push(end);
        top = end;
    }
    ends.push(img.height());
    ends
}

/// The rendered message as an A4 PDF.
pub fn pdf(page: &mail_render::Page) -> Result<Vec<u8>, String> {
    let img = flatten(page);
    let (content_w, content_h) = (PAGE_W - 2.0 * MARGIN, PAGE_H - 2.0 * MARGIN);
    let px_per_pt = img.width() as f32 / content_w;
    let page_px = (content_h * px_per_pt).floor().max(1.0) as u32;
    let mut pages = Vec::new();
    let mut top = 0;
    for end in cuts(&img, page_px) {
        let slice = image::imageops::crop_imm(&img, 0, top, img.width(), end - top).to_image();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 88)
            .encode_image(&slice)
            .map_err(|e| e.to_string())?;
        pages.push((slice.width(), slice.height(), jpeg));
        top = end;
    }
    Ok(write_pdf(&pages, px_per_pt))
}

/// A PDF of A4 pages, each showing one JPEG (width, height, bytes) at the
/// top of the page within the margins, `px_per_pt` pixels to a point.
fn write_pdf(pages: &[(u32, u32, Vec<u8>)], px_per_pt: f32) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    let mut object = |out: &mut Vec<u8>, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", offsets.len()).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };
    // 1: catalog, 2: page tree; then per page: page, contents, image.
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 3 + i * 3))
        .collect();
    object(&mut out, b"<< /Type /Catalog /Pages 2 0 R >>");
    object(
        &mut out,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        )
        .as_bytes(),
    );
    for (i, (w, h, jpeg)) in pages.iter().enumerate() {
        let (page, contents, image) = (3 + i * 3, 4 + i * 3, 5 + i * 3);
        let (draw_w, draw_h) = (*w as f32 / px_per_pt, *h as f32 / px_per_pt);
        object(
            &mut out,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W} {PAGE_H}] \
                 /Resources << /XObject << /Im{page} {image} 0 R >> >> /Contents {contents} 0 R >>"
            )
            .as_bytes(),
        );
        let draw = format!(
            "q {draw_w:.2} 0 0 {draw_h:.2} {MARGIN:.2} {:.2} cm /Im{page} Do Q",
            PAGE_H - MARGIN - draw_h
        );
        object(
            &mut out,
            format!("<< /Length {} >>\nstream\n{draw}\nendstream", draw.len()).as_bytes(),
        );
        let mut body = format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpeg.len()
        )
        .into_bytes();
        body.extend_from_slice(jpeg);
        body.extend_from_slice(b"\nendstream");
        object(&mut out, &body);
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_end_between_lines() {
        // White, with a "line of text" every 10 rows (rows 5..9): dark
        // and light pixels, as letters and the gaps between them.
        let img = image::RgbImage::from_fn(20, 100, |x, y| {
            if y % 10 >= 5 && x % 3 == 0 {
                image::Rgb([0, 0, 0])
            } else {
                image::Rgb([255, 255, 255])
            }
        });
        let ends = cuts(&img, 38);
        // 38 would cut through the line at rows 35..39: moved up to 34.
        assert_eq!(ends[0], 34);
        assert!(ends.windows(2).all(|w| w[1] - w[0] <= 38));
        assert_eq!(*ends.last().unwrap(), 100);
    }

    #[test]
    fn a_pdf_with_a_page_per_slice() {
        let jpeg = |w, h| {
            let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 10, 10]));
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut out)
                .encode_image(&img)
                .unwrap();
            (w, h, out)
        };
        let pdf = write_pdf(
            &[jpeg(100, 140), jpeg(100, 30)],
            100.0 / (PAGE_W - 2.0 * MARGIN),
        );
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let find = |needle: &[u8]| pdf.windows(needle.len()).rposition(|w| w == needle);
        assert!(find(b"/Count 2").is_some());
        // Every object the cross-reference table points at starts there.
        let after = find(b"startxref\n").unwrap() + b"startxref\n".len();
        let tail = std::str::from_utf8(&pdf[after..]).unwrap();
        let xref_at: usize = tail.lines().next().unwrap().parse().unwrap();
        assert!(pdf[xref_at..].starts_with(b"xref"));
        let table = std::str::from_utf8(&pdf[xref_at..]).unwrap();
        for (n, line) in table.lines().skip(3).take(8).enumerate() {
            let offset: usize = line[..10].parse().unwrap();
            assert!(
                pdf[offset..].starts_with(format!("{} 0 obj", n + 1).as_bytes()),
                "object {}",
                n + 1
            );
        }
        // Poppler reads it, when installed.
        if crate::previews::pdf_available() {
            let page = tokio_test_block(crate::previews::pdf_page(pdf.clone()));
            assert!(page.is_ok(), "{page:?}");
        }
    }

    /// A message drawn by the renderer comes out as a PDF Poppler reads,
    /// longer messages on several pages. (`PRINT_PDF=path` keeps it.)
    #[test]
    fn a_message_prints() {
        let summary = MessageSummary {
            subject: "Quarterly <report> & plans".into(),
            from: Address {
                name: Some("Ada Lovelace".into()),
                email: "ada@example.org".into(),
            },
            to: vec![Address {
                name: None,
                email: "bob@example.org".into(),
            }],
            date: chrono::Utc::now(),
            id: 1,
            account_id: 1,
            folder_id: 1,
            uid: 1,
            cc: vec![],
            preview: String::new(),
            unread: false,
            flagged: false,
            message_id: None,
            thread_key: None,
            answered: false,
            has_attachments: false,
            labels: vec![],
            thread_count: 1,
        };
        let paragraphs: String = (1..=60)
            .map(|i| format!("<p>Paragraph {i}: the numbers for this quarter look good, and the plans for the next one are set out below in some detail.</p>"))
            .collect();
        // A message body as the parser gives it, with the HTML set.
        let mut body = mail_core::parse::body(1, b"Subject: x\r\n\r\nx\r\n");
        body.html = Some(format!("<h2>Hello</h2>{paragraphs}"));
        let html = page_html(&summary, &body);
        assert!(html.contains("Quarterly &lt;report&gt; &amp; plans"));
        let page = tokio_test_block(mail_render::Renderer::new().render_all(
            1,
            html,
            mail_render::Options {
                width: PRINT_WIDTH,
                scale: PRINT_SCALE,
                allow_remote: false,
                dark: false,
            },
        ))
        .unwrap();
        let pdf = pdf(&page).unwrap();
        let pages = pdf.windows(10).filter(|w| w == b"/Type /Pag").count() - 1;
        assert!(pages >= 2, "{pages} pages");
        if let Some(path) = std::env::var_os("PRINT_PDF") {
            std::fs::write(path, &pdf).unwrap();
        }
        if crate::previews::pdf_available() {
            assert!(tokio_test_block(crate::previews::pdf_page(pdf)).is_ok());
        }
    }

    fn tokio_test_block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }
}
