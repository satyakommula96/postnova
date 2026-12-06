// SPDX-License-Identifier: GPL-3.0-only

//! The document's loader: `data:` URLs always, remote images only when
//! allowed. Remote style sheets and fonts are never requested: they are
//! taken out of the email before parsing (see `without_remote_styles`),
//! and a download that turns out not to be an image is refused. Images
//! come only from the public internet, never this computer or the local
//! network (see `mail_core::http::public_client`).

use super::*;

/// The document's only way to the outside world.
pub(crate) struct Loader {
    pub(crate) allow_remote: bool,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) in_flight: Arc<AtomicUsize>,
    pub(crate) started: AtomicUsize,
    pub(crate) blocked: AtomicUsize,
    /// The email's tracking pixels: never fetched.
    pub(crate) trackers: crate::trackers::Trackers,
}

impl NetProvider for Loader {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.clone();
        match url.scheme() {
            "data" => match data_url::DataUrl::process(url.as_str())
                .ok()
                .and_then(|d| d.decode_to_vec().ok())
            {
                Some((bytes, _)) => handler.bytes(url.to_string(), Bytes::from(bytes)),
                None => handler.error(url.to_string(), "bad data URL".into()),
            },
            "http" | "https" if self.trackers.urls.contains(url.as_str()) => {
                handler.error(url.to_string(), "tracking pixel".into());
            }
            "http" | "https"
                if self.allow_remote
                    && self.started.fetch_add(1, Ordering::SeqCst) < MAX_REMOTE =>
            {
                let Some(client) = image_client() else {
                    handler.error(url.to_string(), "no HTTPS client".into());
                    return;
                };
                self.in_flight.fetch_add(1, Ordering::SeqCst);
                let in_flight = self.in_flight.clone();
                self.runtime.spawn(async move {
                    match fetch_limited(&client, url.as_str()).await {
                        Ok(bytes) => handler.bytes(url.to_string(), bytes),
                        Err(e) => handler.error(url.to_string(), e),
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                });
            }
            _ => {
                self.blocked.fetch_add(1, Ordering::SeqCst);
                handler.error(url.to_string(), "blocked".into());
            }
        }
    }
}

/// The client for remote images: public servers only. The renderer's
/// tests serve their images from this computer.
#[cfg(not(test))]
fn image_client() -> Option<reqwest::Client> {
    mail_core::http::public_client()
}
#[cfg(test)]
fn image_client() -> Option<reqwest::Client> {
    mail_core::http::client()
}

#[cfg(not(test))]
fn may_fetch(url: &str) -> bool {
    mail_core::http::is_public_url_str(url)
}
#[cfg(test)]
fn may_fetch(_url: &str) -> bool {
    true
}

/// Downloads a remote image, within [`MAX_REMOTE_BYTES`]. Anything that
/// is not an image (a style sheet or font that got past
/// `without_remote_styles`) is refused before its body is read.
pub(crate) async fn fetch_limited(client: &reqwest::Client, url: &str) -> Result<Bytes, String> {
    if !may_fetch(url) {
        return Err("not a public address".into());
    }
    let mut response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(response.status().to_string());
    }
    let declared = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase());
    // A declared type that is not an image is refused at once; without
    // one (or a vague one), the bytes must look like an image.
    let sniff = match declared.as_deref() {
        Some(t) if t.starts_with("image/") => false,
        None => true,
        Some(t) if t.starts_with("application/octet-stream") || t.starts_with("binary/") => true,
        Some(t) => return Err(format!("not an image ({t})")),
    };
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_REMOTE_BYTES {
            return Err("too large".into());
        }
    }
    if sniff && !looks_like_an_image(&body) {
        return Err("not an image".into());
    }
    Ok(Bytes::from(body))
}

/// Whether `bytes` start like an image file Blitz can show: PNG, JPEG,
/// GIF, WebP, BMP, ICO, AVIF or SVG.
pub(crate) fn looks_like_an_image(bytes: &[u8]) -> bool {
    let starts = |magic: &[u8]| bytes.starts_with(magic);
    starts(b"\x89PNG\r\n\x1a\n")
        || starts(b"\xff\xd8\xff")
        || starts(b"GIF87a")
        || starts(b"GIF89a")
        || (starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
        || starts(b"BM")
        || starts(b"\0\0\x01\0")
        || bytes
            .get(4..12)
            .is_some_and(|b| b == b"ftypavif" || b == b"ftypavis")
        || {
            // SVG, perhaps after an XML declaration and comments.
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
            head.trim_start().starts_with("<svg")
                || (head.contains("<svg") && head.trim_start().starts_with("<?xml"))
        }
}
