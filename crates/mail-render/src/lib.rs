// SPDX-License-Identifier: GPL-3.0-only

//! Renders email HTML and CSS to pixels with Blitz, a Rust HTML/CSS engine:
//! no WebView, no JavaScript.
//!
//! Networking is off unless asked for: the document's loader serves `data:`
//! URLs (inline images) and refuses everything else, so remote images,
//! style sheets and fonts — and the tracking pixels among them — are never
//! requested. With `allow_remote`, `http(s)` images, and only images, are
//! fetched with limits on count, size and time.
//!
//! Blitz documents cannot move between threads, so one renderer thread owns
//! them; [`Renderer`] talks to it over a channel.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{BaseDocument, DocumentConfig};
use blitz_html::HtmlDocument;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use tokio::sync::oneshot;

mod boxes;
mod dark;
mod html;
mod net;
mod page;
mod selection;
pub use selection::QUOTE_SWITCH;
mod tables;
mod trackers;
mod worker;

use boxes::*;
use dark::*;
use html::{color_emoji, sane_lengths, without_remote_styles, word_break_opportunities};
pub use html::{for_browser, inline_cid_images};

/// Lays `html` out at `width` and paints it, as the reader does, but on
/// this thread and with nothing fetched: for fuzzing.
#[cfg(feature = "fuzz")]
pub fn render_now(html: &str, width: u32, dark: bool) {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    let runtime = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
    });
    let options = Options {
        width,
        scale: 1.0,
        allow_remote: false,
        dark,
    };
    let _ = page::finish(page::start(html, options, runtime.handle(), true));
}
use net::*;
use page::*;
use selection::*;
use tables::*;
use worker::*;

/// Pages taller than this (in CSS pixels) are cut off. About 40 screens.
const MAX_HEIGHT: f32 = 100_000.0;
/// Pages are painted in strips this tall (physical pixels): GPUs limit
/// texture size, and no single huge buffer is needed.
pub const TILE_HEIGHT: u32 = 2048;
/// Rows painted at once by [`Renderer::render`]: a screen or more.
const FIRST_ROWS: u32 = 4096;
/// Strips to ask for in one [`Renderer::paint`] call. Small batches let a
/// newly opened message jump ahead of the rest of a long one.
pub const STRIPS_PER_JOB: usize = 2;
/// Pixel memory a page may use; very tall pages are painted at a lower
/// scale to stay within it.
const MAX_PIXEL_BYTES: f64 = 512.0 * 1024.0 * 1024.0;
/// Widest canvas painted for content that overflows the pane.
const MAX_WIDTH: f32 = 4_000.0;
/// Documents kept for link lookups and for painting the rest of a page,
/// until [`Renderer::hold`] says which are needed. Those of messages on
/// screen are kept beyond this, up to [`MAX_DOCUMENTS`].
const KEEP_DOCUMENTS: usize = 6;
const MAX_DOCUMENTS: usize = 16;
/// Remote image limits.
const MAX_REMOTE: usize = 60;
const MAX_REMOTE_BYTES: usize = 8 * 1024 * 1024;
const REMOTE_WAIT: Duration = Duration::from_secs(10);

/// Error for a job dropped because its message is no longer shown (see
/// [`Renderer::retain`]) or a newer render of it is queued.
pub const CANCELLED: &str = "cancelled";

/// Error from [`Renderer::paint`] when the page's document was let go
/// (too many open): render it again.
pub const EVICTED: &str = "the page is no longer kept";

/// Light background and safe defaults under the email's own styles.
/// Quotes are indented on the left only, and quoted messages
/// (`<blockquote type="cite">`) marked with a bar, as mail clients show
/// them: a browser's 40px on both sides, once per reply, leaves a long
/// thread little room in a narrow pane.
const BASE_STYLE: &str = "html{background:#ffffff;color:#1f1f1f;font-family:sans-serif}body{margin:16px;overflow-wrap:break-word}blockquote{margin:1em 0 1em 16px}blockquote[type=cite]{margin:0 0 0 4px;padding-left:10px;border-left:2px solid #c8c8c8}img[align=middle i],img[align=absmiddle i],img[align=center i]{vertical-align:middle}img[align=top i]{vertical-align:top}";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Layout width in CSS pixels.
    pub width: u32,
    /// Display scale (physical pixels per CSS pixel).
    pub scale: f32,
    pub allow_remote: bool,
    /// Paint dark: lightness is inverted (hues kept), images left as they are.
    pub dark: bool,
}

/// Where a strip goes, painted or not: strips follow each other from the
/// page's top (physical pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub width: u32,
    pub height: u32,
    pub wide: bool,
}

/// One painted strip of a page: RGBA pixels, `width` × `height`.
///
/// Where the content is no wider than the pane, strips are the pane's width;
/// stretches with wider content (a wide table) are painted `Page::width`
/// wide and marked `wide`, so they can scroll sideways on their own while
/// the rest of the message stays put, as in a browser.
#[derive(Clone)]
pub struct Strip {
    pub pixels: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub wide: bool,
}

/// A rendered email as RGBA pixels.
#[derive(Clone)]
pub struct Page {
    pub key: u64,
    /// Identifies this render, for [`Renderer::paint`]: a message
    /// rendered again (even with the same options) gets a new one.
    pub generation: u64,
    pub options: Options,
    /// Physical size of the whole page.
    pub width: u32,
    pub height: u32,
    /// Display scale the page was painted at (may be below the requested
    /// scale for very tall pages).
    pub scale: f32,
    /// The page's strips from the top, painted or not.
    pub places: Vec<Place>,
    /// The first of them, painted. [`Renderer::render`] paints a screen or
    /// so, as a long page takes time and hundreds of megabytes whole;
    /// [`Renderer::paint`] paints any of the others.
    pub tiles: Vec<Strip>,
    /// Remote images that were not loaded (tracking pixels aside).
    pub blocked: usize,
    /// Sites whose tracking pixels were found and never loaded, even with
    /// remote images allowed.
    pub trackers: Vec<String>,
    /// The page was taller than the limit and was cut off.
    pub truncated: bool,
    /// The colour the page is painted on (RGB), darkened in dark mode, for
    /// the room around it.
    pub background: [u8; 3],
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("key", &self.key)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("tiles", &self.tiles.len())
            .field("places", &self.places.len())
            .field("blocked", &self.blocked)
            .field("trackers", &self.trackers)
            .finish()
    }
}

/// Rows of a painted strip repainted after the text selection changed:
/// replace rows `top..top + height` of strip number `strip` (counting from
/// the page's first) with `pixels` (`width` × `height` RGBA).
#[derive(Clone)]
pub struct Patch {
    pub strip: usize,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// What a selection takes whole: a double click selects words, a triple
/// click paragraphs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Character,
    Word,
    Paragraph,
}

/// A page's text selection, from [`Renderer::select`].
#[derive(Clone, Default)]
pub struct Selection {
    /// The selected text, if any.
    pub text: Option<String>,
    /// Painted rows that changed.
    pub patches: Vec<Patch>,
}

impl std::fmt::Debug for Selection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Selection")
            .field("chars", &self.text.as_ref().map(|t| t.chars().count()))
            .field("patches", &self.patches.len())
            .finish()
    }
}

/// Strips of a page by their number, from [`Renderer::paint`].
#[derive(Clone)]
pub struct Strips {
    pub tiles: Vec<(usize, Strip)>,
}

impl std::fmt::Debug for Strips {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Strips")
            .field("tiles", &self.tiles.len())
            .finish()
    }
}

/// Handle to the renderer thread. Cheap to clone.
#[derive(Clone)]
pub struct Renderer {
    jobs: std::sync::mpsc::Sender<Job>,
    live: Live,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    pub fn new() -> Self {
        let (jobs, rx) = std::sync::mpsc::channel::<Job>();
        let live: Live = Arc::default();
        let thread_live = live.clone();
        std::thread::Builder::new()
            .name("mail-render".into())
            .spawn(move || run(rx, thread_live))
            .expect("renderer thread starts");
        Self { jobs, live }
    }

    /// Only messages in `keys` are on screen: queued jobs for any other key
    /// are answered with [`CANCELLED`] instead of being run, so moving on
    /// from a long email does not wait for it to finish.
    pub fn retain(&self, keys: impl IntoIterator<Item = u64>) {
        let keys: HashSet<u64> = keys.into_iter().collect();
        if let Ok(mut live) = self.live.lock() {
            live.shown = Some(keys);
        }
    }

    /// The pages in use: the documents of all others are let go of, once
    /// the jobs already waiting are done.
    pub fn hold(&self, keys: impl IntoIterator<Item = u64>) {
        let keys: HashSet<u64> = keys.into_iter().collect();
        if let Ok(mut live) = self.live.lock() {
            if live.held.as_ref() == Some(&keys) {
                return;
            }
            live.held = Some(keys);
        }
        let _ = self.jobs.send(Job::Tidy);
    }

    /// Lays out `html` and paints its first strips. `key` identifies the
    /// message for later [`Self::paint`] and [`Self::link_at`] calls.
    pub async fn render(&self, key: u64, html: String, options: Options) -> Result<Page, String> {
        let (reply, rx) = oneshot::channel();
        self.jobs
            .send(Job::Render {
                key,
                html,
                options,
                reply,
            })
            .map_err(|_| "renderer stopped".to_string())?;
        rx.await.map_err(|_| "renderer stopped".to_string())?
    }

    /// Paints `strips` (numbers in [`Page::places`]) of `key`'s page from
    /// render `generation` ([`Page::generation`]). Errors: [`CANCELLED`] when that render was
    /// replaced or the message is off screen, [`EVICTED`] when it must be
    /// rendered again, anything else when painting failed.
    pub async fn paint(
        &self,
        key: u64,
        generation: u64,
        strips: Vec<usize>,
    ) -> Result<Strips, String> {
        let (reply, rx) = oneshot::channel();
        self.jobs
            .send(Job::Paint {
                key,
                generation,
                strips,
                reply,
            })
            .map_err(|_| "renderer stopped".to_string())?;
        rx.await.map_err(|_| "renderer stopped".to_string())?
    }

    /// [`Self::render`] followed by [`Self::paint`] until the whole
    /// page is painted. Runs to the end whatever [`Self::retain`] says,
    /// so `key` should be one the reader does not use.
    pub async fn render_all(
        &self,
        key: u64,
        html: String,
        options: Options,
    ) -> Result<Page, String> {
        /// Wanted until done, or dropped half way.
        struct Whole<'a>(&'a Live, u64);
        impl Drop for Whole<'_> {
            fn drop(&mut self) {
                if let Ok(mut live) = self.0.lock() {
                    live.whole.remove(&self.1);
                }
            }
        }
        if let Ok(mut live) = self.live.lock() {
            live.whole.insert(key);
        }
        let _whole = Whole(&self.live, key);
        let mut page = self.render(key, html, options).await?;
        while page.tiles.len() < page.places.len() {
            let next = page.tiles.len()..page.places.len();
            let next = next.take(STRIPS_PER_JOB).collect();
            let strips = self.paint(key, page.generation, next).await?;
            page.tiles.extend(strips.tiles.into_iter().map(|(_, s)| s));
        }
        Ok(page)
    }

    /// Selects the text of `key`'s page (render `generation`) from one
    /// CSS-pixel position to another, as a pointer dragged from `from` to
    /// `to` would; `None` clears the selection. With a larger `unit`, both
    /// ends grow to take in whole words or paragraphs. Returns the selected
    /// text and the rows that changed in `strips`, those the caller has;
    /// strips painted later have the selection in them.
    pub async fn select(
        &self,
        key: u64,
        generation: u64,
        span: Option<((f32, f32), (f32, f32))>,
        unit: Unit,
        strips: Vec<usize>,
    ) -> Result<Selection, String> {
        let (reply, rx) = oneshot::channel();
        self.jobs
            .send(Job::Select {
                key,
                generation,
                span,
                unit,
                strips,
                reply,
            })
            .map_err(|_| "renderer stopped".to_string())?;
        rx.await.map_err(|_| "renderer stopped".to_string())?
    }

    /// The link under CSS-pixel position (x, y) of a rendered page.
    pub async fn link_at(&self, key: u64, x: f32, y: f32) -> Option<String> {
        let (reply, rx) = oneshot::channel();
        self.jobs.send(Job::LinkAt { key, x, y, reply }).ok()?;
        rx.await.ok()?
    }
}

/// Cell padding never shrinks below this (CSS pixels a side).
const MIN_CELL_PADDING: f32 = 4.0;

/// Words longer than this (paths, IDs, hashes) may break anywhere in a
/// table cell.
const LONG_WORD: usize = 40;

/// Fonts asked for first for emoji, so they show in colour: the email's
/// own fonts (Arial and the like) fall back to symbol fonts with plain
/// black glyphs before reaching an emoji font.
const EMOJI_FONTS: &str =
    "'Noto Color Emoji','Apple Color Emoji','Segoe UI Emoji','Twemoji Mozilla',emoji";

#[cfg(test)]
mod tests;
