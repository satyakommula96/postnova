// SPDX-License-Identifier: GPL-3.0-only

//! Previews of attachments in the reader: images at once, the first page
//! of a PDF when asked for (Poppler's `pdftoppm` reads it, and a file
//! someone mailed you is only handed to it on request). Other files show
//! an icon of their kind.

use std::time::Duration;

use cosmic::widget;

/// What an attachment's card shows of it.
#[derive(Debug, Clone)]
pub enum Preview {
    /// A picture: an image, or a PDF's first page.
    Image(widget::image::Handle),
}

/// A PDF is not handed to `pdftoppm` past this size, and the rendering
/// is given up after this long.
pub const MAX_PDF_BYTES: usize = 30 * 1024 * 1024;
const PDF_TIMEOUT: Duration = Duration::from_secs(10);
/// Width of a PDF page preview, in pixels (the card's, at 2× scale).
const PDF_WIDTH: u32 = 440;

/// The icon of an attachment's kind (from the desktop's icon theme), by
/// its MIME type, else its extension: many senders call every file
/// application/octet-stream.
pub fn icon_name(mime: &str, name: &str) -> &'static str {
    let mime = mime.to_ascii_lowercase();
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let by_mime = match mime.split('/').next().unwrap_or("") {
        "image" => Some("image-x-generic-symbolic"),
        "audio" => Some("audio-x-generic-symbolic"),
        "video" => Some("video-x-generic-symbolic"),
        _ => match mime.as_str() {
            "application/pdf" | "application/msword" | "application/rtf" => {
                Some("x-office-document-symbolic")
            }
            "text/csv" | "application/vnd.ms-excel" => Some("x-office-spreadsheet-symbolic"),
            "application/vnd.ms-powerpoint" => Some("x-office-presentation-symbolic"),
            "text/calendar" | "application/ics" => Some("x-office-calendar-symbolic"),
            "text/vcard" | "text/x-vcard" => Some("x-office-address-book-symbolic"),
            "application/pgp-keys" | "application/pgp-signature" => {
                Some("dialog-password-symbolic")
            }
            "application/zip"
            | "application/gzip"
            | "application/x-tar"
            | "application/x-7z-compressed"
            | "application/vnd.rar" => Some("package-x-generic-symbolic"),
            m if m.contains("wordprocessingml") || m.contains("opendocument.text") => {
                Some("x-office-document-symbolic")
            }
            m if m.contains("spreadsheetml") || m.contains("opendocument.spreadsheet") => {
                Some("x-office-spreadsheet-symbolic")
            }
            m if m.contains("presentationml") || m.contains("opendocument.presentation") => {
                Some("x-office-presentation-symbolic")
            }
            _ => None,
        },
    };
    by_mime.unwrap_or(match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "heic" | "tif" | "tiff" => {
            "image-x-generic-symbolic"
        }
        "mp3" | "wav" | "ogg" | "oga" | "flac" | "m4a" | "opus" | "aac" => {
            "audio-x-generic-symbolic"
        }
        "mp4" | "mkv" | "mov" | "webm" | "avi" | "m4v" => "video-x-generic-symbolic",
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "pages" | "epub" => "x-office-document-symbolic",
        "xls" | "xlsx" | "ods" | "csv" | "tsv" | "numbers" => "x-office-spreadsheet-symbolic",
        "ppt" | "pptx" | "odp" | "key" => "x-office-presentation-symbolic",
        "ics" | "vcs" => "x-office-calendar-symbolic",
        "vcf" => "x-office-address-book-symbolic",
        "asc" | "gpg" | "pgp" | "sig" => "dialog-password-symbolic",
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" => {
            "package-x-generic-symbolic"
        }
        "exe" | "msi" | "appimage" | "deb" | "rpm" | "flatpak" | "dmg" | "apk" => {
            "application-x-executable-symbolic"
        }
        _ => "text-x-generic-symbolic",
    })
}

/// Whether an attachment is a PDF.
pub fn is_pdf(mime: &str, name: &str) -> bool {
    mime.eq_ignore_ascii_case("application/pdf") || name.to_ascii_lowercase().ends_with(".pdf")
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
        assert!(is_pdf("application/octet-stream", "Invoice.PDF"));
        let icon = icon_name;
        assert_eq!(icon("image/jpeg", "a"), "image-x-generic-symbolic");
        assert_eq!(icon("application/pdf", "a"), "x-office-document-symbolic");
        // The extension says more than a generic type.
        assert_eq!(
            icon("application/octet-stream", "Q3.XLSX"),
            "x-office-spreadsheet-symbolic"
        );
        assert_eq!(
            icon(
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                "deck"
            ),
            "x-office-presentation-symbolic"
        );
        assert_eq!(
            icon("text/calendar", "invite"),
            "x-office-calendar-symbolic"
        );
        assert_eq!(
            icon("application/zip", "logs.zip"),
            "package-x-generic-symbolic"
        );
        assert_eq!(icon("text/html", "page.html"), "text-x-generic-symbolic");
        assert_eq!(
            icon("application/octet-stream", "README"),
            "text-x-generic-symbolic"
        );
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
