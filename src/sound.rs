// SPDX-License-Identifier: GPL-3.0-only

//! The sounds for new mail and meeting reminders: Postnova's own (made by
//! `scripts/make-sounds.py`, built into the app) or the desktop sound
//! theme's (freedesktop sound theme spec), played through PipeWire or
//! PulseAudio.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The theme's sound names for new mail, most specific first.
const NEW_MAIL: &[&str] = &["message-new-email", "message-new-instant", "message"];
/// The theme's sound names for a reminder.
const REMINDER: &[&str] = &["alarm-clock-elapsed", "bell", "message"];
/// Themes to search, in order. Pop is COSMIC's default sound theme.
const THEMES: &[&str] = &["Pop", "freedesktop"];
const PLAYERS: &[&str] = &["pw-play", "paplay"];

/// The setting for the desktop theme's sound.
pub const SYSTEM: &str = "system";
/// The setting for no sound.
pub const OFF: &str = "off";

macro_rules! sounds {
    ($kind:literal: $($name:literal),+ $(,)?) => {
        &[$(($name, include_bytes!(concat!("../resources/sounds/", $kind, "-", $name, ".wav")))),+]
    };
}

/// Postnova's new-mail chimes: the setting's value and the sound.
pub const MAIL: &[(&str, &[u8])] = sounds!("mail":
    "rise", "glass", "arrive", "drop", "tap-tap", "fall", "warm", "sparkle", "breeze");
/// Postnova's reminder sounds.
pub const REMINDERS: &[(&str, &[u8])] = sounds!(
    "reminder": "ding-dong", "three-bells", "gather", "gong", "glow", "steps", "heads-up",
    "wind-chime", "pulse"
);

/// Plays the new-mail sound `choice` (a name from `MAIL`, or `SYSTEM`)
/// without blocking.
pub fn play_new_mail(choice: &str) {
    play(choice, "mail", MAIL, NEW_MAIL);
}

/// Plays the reminder sound `choice` (a name from `REMINDERS`, `SYSTEM`
/// or `OFF`) without blocking.
pub fn play_reminder(choice: &str) {
    play(choice, "reminder", REMINDERS, REMINDER);
}

fn play(choice: &str, kind: &'static str, own: &'static [(&str, &[u8])], theme: &'static [&str]) {
    if choice == OFF {
        return;
    }
    let choice = choice.to_owned();
    std::thread::spawn(move || {
        let file = match own.iter().find(|(name, _)| *name == choice) {
            Some((name, bytes)) => written(kind, name, bytes),
            // The theme's, also for a choice this version does not have.
            None => find(theme),
        };
        let Some(file) = file else {
            tracing::debug!(kind, "no sound found in the sound theme");
            return;
        };
        for player in PLAYERS {
            match Command::new(player)
                .arg(&file)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(status) if status.success() => {
                    tracing::debug!(player, kind, "played sound");
                    return;
                }
                // Installed but could not play: in a Flatpak, pw-play has
                // no PipeWire socket while paplay reaches the PulseAudio
                // one. Try the next player.
                Ok(status) => {
                    tracing::debug!(player, kind, %status, "player failed, trying the next");
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    tracing::warn!(player, "could not play sound: {e}");
                    return;
                }
            }
        }
        tracing::debug!("no sound player (pw-play or paplay) could play");
    });
}

/// One of Postnova's sounds as a file the player can open: written to the
/// cache once (again if it changed).
fn written(kind: &str, name: &str, bytes: &[u8]) -> Option<PathBuf> {
    written_in(
        &dirs::cache_dir()?.join("postnova").join("sounds"),
        kind,
        name,
        bytes,
    )
}

fn written_in(dir: &Path, kind: &str, name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let path = dir.join(format!("{kind}-{name}.wav"));
    let current = std::fs::metadata(&path).is_ok_and(|m| m.len() == bytes.len() as u64);
    if !current {
        std::fs::create_dir_all(dir).ok()?;
        // Written beside and moved into place, so a player never reads half.
        let partial = dir.join(format!(".{kind}-{name}.wav.part"));
        std::fs::write(&partial, bytes).ok()?;
        std::fs::rename(&partial, &path).ok()?;
    }
    Some(path)
}

fn find(names: &[&str]) -> Option<PathBuf> {
    let mut bases: Vec<PathBuf> = dirs::data_dir()
        .map(|d| d.join("sounds"))
        .into_iter()
        .collect();
    let data_dirs =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    bases.extend(
        data_dirs
            .split(':')
            .filter(|d| !d.is_empty())
            .map(|d| Path::new(d).join("sounds")),
    );

    for name in names {
        for theme in THEMES {
            for base in &bases {
                if let Some(found) = search(&base.join(theme).join("stereo"), name, 2) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Looks for `name.{oga,ogg,wav}` in `dir` and its subfolders.
fn search(dir: &Path, name: &str, depth: u8) -> Option<PathBuf> {
    for ext in ["oga", "ogg", "wav"] {
        let candidate = dir.join(format!("{name}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if depth == 0 {
        return None;
    }
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    subdirs
        .into_iter()
        .find_map(|d| search(&d, name, depth - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sound_in_nested_theme_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Pop/stereo/notification");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("message-new-email.oga"), b"x").unwrap();
        let found = search(&tmp.path().join("Pop/stereo"), "message-new-email", 2).unwrap();
        assert!(found.ends_with("notification/message-new-email.oga"));
        assert!(search(&tmp.path().join("Pop/stereo"), "missing", 2).is_none());
    }

    #[test]
    fn every_sound_is_a_short_wav() {
        for (name, bytes) in MAIL.iter().chain(REMINDERS) {
            assert_eq!(&bytes[..4], b"RIFF", "{name}");
            assert_eq!(&bytes[8..12], b"WAVE", "{name}");
            // 48 kHz, 16 bit, mono: under a second and a half.
            assert!(bytes.len() < 48_000 * 2 * 3 / 2 + 100, "{name} is too long");
        }
    }

    #[test]
    fn a_sound_is_written_once_for_the_player() {
        let tmp = tempfile::tempdir().unwrap();
        let (name, bytes) = MAIL[0];
        let path = written_in(tmp.path(), "mail", name, bytes).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(written_in(tmp.path(), "mail", name, bytes).unwrap(), path);
    }
}
