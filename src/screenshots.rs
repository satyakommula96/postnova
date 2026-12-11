// SPDX-License-Identifier: GPL-3.0-only

//! Store screenshots. With `POSTNOVA_SCREENSHOTS=<dir>` the app walks
//! through its main views, saves the window as a PNG at each step and
//! quits. Run it on the demo profile (see
//! `packaging/screenshots/README.md`), never on real mail.

use std::path::PathBuf;
use std::time::Duration;

/// Where to save the screenshots, when taking them.
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("POSTNOVA_SCREENSHOTS")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// One view to show and capture.
#[derive(Debug, Clone, Copy)]
pub enum Step {
    /// The conversation whose subject contains `subject`, its HTML scaled
    /// to the pane's width when `fit`.
    Open { subject: &'static str, fit: bool },
    /// The calendar, as it opens.
    Calendar,
    /// The contacts, beside the mail.
    Contacts,
}

const fn open(subject: &'static str, fit: bool) -> Step {
    Step::Open { subject, fit }
}

/// The views, and the file each is saved to. (The composer is left out:
/// window captures do not include a text editor's text.)
pub const TOUR: &[(Step, &str)] = &[
    (open("Q1 roadmap review", false), "1-conversation.png"),
    (open("Issue 42", true), "2-newsletter.png"),
    (open("Design review", false), "3-invitation.png"),
    (
        open("Photos from the mountain trip", false),
        "4-attachments.png",
    ),
    (Step::Calendar, "5-calendar.png"),
    (Step::Contacts, "6-contacts.png"),
];

/// Time for a view to load and render before it is captured.
pub const SETTLE: Duration = Duration::from_millis(2500);

/// Time for the first sync before the tour starts.
pub const START: Duration = Duration::from_secs(6);

/// Saves a window capture as a PNG.
pub fn save(shot: &cosmic::iced::window::Screenshot, file: &str) -> Result<PathBuf, String> {
    let dir = dir().ok_or("POSTNOVA_SCREENSHOTS is not set")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(file);
    image::save_buffer(
        &path,
        &shot.rgba,
        shot.size.width,
        shot.size.height,
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| e.to_string())?;
    Ok(path)
}

/// Where to save a recording's frames, when recording. With
/// `POSTNOVA_RECORD=<dir>` the app plays [`SCENES`], saves the window
/// every [`FRAME_EVERY`] as `frame-<n>-<ms>.png` (`ms` since the first
/// frame) and quits; `packaging/screenshots/record-tour.sh` makes the
/// README's GIF from them. Like the screenshots, only on the demo profile.
pub fn record_dir() -> Option<PathBuf> {
    std::env::var_os("POSTNOVA_RECORD")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// One moment of the recorded tour.
#[derive(Debug, Clone, Copy)]
pub enum Scene {
    /// The inbox as it is.
    Inbox,
    /// The conversation whose subject contains the text; its HTML fitted
    /// to the pane when `true`.
    Open(&'static str, bool),
    /// Chat-style conversations on or off.
    Chat(bool),
    /// Searching for the text (empty: the search cleared).
    Search(&'static str),
    /// ☰: the folders hidden or shown.
    Folders,
    /// The calendar in its month, week or day view.
    Month,
    Week,
    Day,
    /// The contacts beside the mail.
    Contacts,
    /// The contacts filtered by the text.
    FindContact(&'static str),
}

/// The recorded tour: each scene and how long it is held, in ms.
pub const SCENES: &[(Scene, u64)] = &[
    (Scene::Inbox, 1200),
    (Scene::Open("Q1 roadmap review", false), 2600),
    (Scene::Chat(true), 3000),
    (Scene::Chat(false), 0),
    (Scene::Open("Issue 42", true), 3000),
    (Scene::Open("Design review", false), 3000),
    (Scene::Search("from:jonas"), 1500),
    (Scene::Open("mountain trip", false), 2200),
    (Scene::Search(""), 300),
    (Scene::Open("Q1 roadmap review", false), 800),
    (Scene::Folders, 1600),
    (Scene::Folders, 1000),
    (Scene::Month, 2600),
    (Scene::Week, 2200),
    (Scene::Day, 2000),
    (Scene::Contacts, 2000),
    (Scene::FindContact("lumen"), 2200),
];

/// How often a frame is taken while recording (about 8 a second, less
/// the time a capture takes).
pub const FRAME_EVERY: Duration = Duration::from_millis(110);

static FIRST_FRAME: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Saves a recording's frame, in the background. It is written under a
/// temporary name and renamed when complete, so a frame cut off by the
/// app quitting is never taken for a whole one.
pub fn save_frame(shot: cosmic::iced::window::Screenshot) {
    let Some(dir) = record_dir() else { return };
    let first = *FIRST_FRAME.get_or_init(std::time::Instant::now);
    let ms = first.elapsed().as_millis();
    let n = FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::thread::spawn(move || {
        let _ = std::fs::create_dir_all(&dir);
        let part = dir.join(format!("frame-{n:05}-{ms:06}.part"));
        let done = dir.join(format!("frame-{n:05}-{ms:06}.png"));
        let saved = image::save_buffer_with_format(
            &part,
            &shot.rgba,
            shot.size.width,
            shot.size.height,
            image::ExtendedColorType::Rgba8,
            image::ImageFormat::Png,
        );
        match saved {
            Ok(()) => {
                let _ = std::fs::rename(&part, &done);
            }
            Err(e) => tracing::warn!("frame not saved: {e}"),
        }
    });
}
