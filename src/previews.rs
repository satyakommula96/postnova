// SPDX-License-Identifier: GPL-3.0-only

//! Previews of attachments in the reader: images and text at once, the
//! first page of a PDF when asked for (Poppler's `pdftoppm` reads it, and
//! a file someone mailed you is only handed to it on request).

use std::time::Duration;

use cosmic::widget;

/// What an attachment's card shows of it.
#[derive(Debug, Clone)]
pub enum Preview {
    /// A picture: an image, or a PDF's first page.
    Image(widget::image::Handle),
    /// The first lines of a text file.
    Text(String),
}

/// Lines and characters a line of a text preview shows.
const TEXT_LINES: usize = 10;
const LINE_CHARS: usize = 100;
/// A PDF is not handed to `pdftoppm` past this size, and the rendering
/// is given up after this long.
pub const MAX_PDF_BYTES: usize = 30 * 1024 * 1024;
const PDF_TIMEOUT: Duration = Duration::from_secs(10);
/// Width of a PDF page preview, in pixels (the card's, at 2× scale).
const PDF_WIDTH: u32 = 440;

/// Whether an attachment is text worth previewing (not HTML, which would
/// show as markup).
pub fn is_text(mime: &str, name: &str) -> bool {
    let mime = mime.to_ascii_lowercase();
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    // A calendar file is text, but its lines mean nothing to read.
    if mime == "text/calendar" || mime == "application/ics" || ext == "ics" || ext == "vcs" {
        return false;
    }
    (mime.starts_with("text/") && mime != "text/html")
        || matches!(
            mime.as_str(),
            "application/json" | "application/xml" | "application/x-yaml" | "application/toml"
        )
        || matches!(
            ext.as_str(),
            "txt"
                | "csv"
                | "tsv"
                | "log"
                | "md"
                | "json"
                | "xml"
                | "yaml"
                | "yml"
                | "toml"
                | "ini"
                | "conf"
                | "diff"
                | "patch"
                | "rs"
                | "py"
                | "sh"
                | "c"
                | "h"
                | "js"
                | "ts"
                | "go"
                | "java"
        )
}

/// Whether an attachment is a PDF.
pub fn is_pdf(mime: &str, name: &str) -> bool {
    mime.eq_ignore_ascii_case("application/pdf") || name.to_ascii_lowercase().ends_with(".pdf")
}

/// The first lines of a text file; `None` for one that is not text after
/// all (binary bytes in it).
pub fn text(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(16 * 1024)];
    if head.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(head);
    let lines: Vec<String> = text
        .lines()
        .take(TEXT_LINES)
        .map(|l| {
            let l = l.replace('\t', "    ");
            match l.char_indices().nth(LINE_CHARS) {
                Some((cut, _)) => format!("{}…", &l[..cut]),
                None => l,
            }
        })
        .collect();
    let preview = lines.join("\n").trim_end().to_owned();
    (!preview.is_empty()).then_some(preview)
}

/// Whether PDF previews can be made: `pdftoppm` is installed (looked
/// for once).
pub fn pdf_available() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|dir| dir.join("pdftoppm").is_file())
        })
    })
}

/// The first page of a PDF as a PNG, rendered by `pdftoppm` from memory
/// (nothing is written to disk), within [`PDF_TIMEOUT`].
pub async fn pdf_page(pdf: Vec<u8>) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncWriteExt;
    if pdf.len() > MAX_PDF_BYTES {
        return Err("too large to preview".into());
    }
    let mut child = tokio::process::Command::new("pdftoppm")
        .args(["-png", "-singlefile", "-f", "1", "-l", "1", "-scale-to-x"])
        .arg(PDF_WIDTH.to_string())
        .args(["-scale-to-y", "-1", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("pdftoppm: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("pdftoppm: no input")?;
    let run = async move {
        // Written while the output is read, so a full pipe cannot stall.
        let feed = async move {
            let _ = stdin.write_all(&pdf).await;
            drop(stdin);
        };
        let (_, output) = tokio::join!(feed, child.wait_with_output());
        output
    };
    let output = tokio::time::timeout(PDF_TIMEOUT, run)
        .await
        .map_err(|_| "pdftoppm took too long".to_owned())?
        .map_err(|e| format!("pdftoppm: {e}"))?;
    if output.status.success() && output.stdout.starts_with(b"\x89PNG") {
        Ok(output.stdout)
    } else {
        Err("this PDF could not be previewed".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_of_attachments() {
        assert!(is_text("text/plain", "notes"));
        assert!(is_text("application/octet-stream", "data.CSV"));
        assert!(!is_text("text/html", "page.html"));
        assert!(!is_text("image/png", "a.png"));
        assert!(!is_text("text/calendar", "attachment"));
        assert!(!is_text("application/ics", "invite.ics"));
        assert!(is_pdf("application/octet-stream", "Invoice.PDF"));
    }

    #[test]
    fn text_previews_show_the_first_lines() {
        let long = "x".repeat(150);
        let file = format!("one\n\ttwo\n{long}\n4\n5\n6\n7\n8\n9\n10\n11\n");
        let preview = text(file.as_bytes()).unwrap();
        let lines: Vec<&str> = preview.lines().collect();
        assert_eq!(lines.len(), 10);
        assert_eq!(lines[1], "    two");
        assert_eq!(lines[2].chars().count(), 101);
        assert!(lines[2].ends_with('…'));
        assert_eq!(text(b"PK\x03\x04\0\0binary"), None);
        assert_eq!(text(b"  \n\n"), None);
    }

    #[tokio::test]
    async fn the_first_page_of_a_pdf() {
        if !pdf_available() {
            return;
        }
        let pdf = b"%PDF-1.1\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n";
        let png = pdf_page(pdf.to_vec()).await.unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert!(pdf_page(b"not a pdf".to_vec()).await.is_err());
    }
}
