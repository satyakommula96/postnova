// SPDX-License-Identifier: GPL-3.0-only

//! Command-line options, and the actions they send to a running instance.

use super::*;

/// Command-line options.
#[derive(Debug, Clone, Default)]
pub struct Flags {
    /// Start without a window (at login).
    pub hidden: bool,
    /// A `mailto:` link to write a message to (the app is the desktop's
    /// mail handler).
    pub mailto: Option<String>,
    /// `--compose`: start a new message.
    pub compose: bool,
    /// `--open <id>`: show this message (from the panel applet).
    pub open: Option<MessageId>,
    /// `--refresh`: check for new mail, without showing the window.
    pub refresh: bool,
    /// `--quit`: stop a running instance (from the panel applet).
    pub quit: bool,
    /// `--calendar <YYYY-MM-DD>`: show the calendar on this day (from the
    /// panel applet's events).
    pub calendar: Option<chrono::NaiveDate>,
    /// `open` as typed, handed to a running instance.
    open_arg: Option<String>,
    /// `calendar` as typed, handed to a running instance.
    calendar_arg: Option<String>,
}

impl Flags {
    /// Reads the command line: `--background`, `--compose`, `--open <id>`,
    /// `--calendar <day>`, `--refresh`, `--quit`, or a `mailto:` link.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Self {
        let mut flags = Self::default();
        let mut args = args.into_iter().peekable();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                crate::background::FLAG => flags.hidden = true,
                "--compose" => flags.compose = true,
                "--refresh" => flags.refresh = true,
                "--quit" => flags.quit = true,
                "--open" => {
                    flags.open_arg = args.next();
                    flags.open = flags.open_arg.as_deref().and_then(|id| id.parse().ok());
                }
                "--calendar" => {
                    flags.calendar_arg = args.next();
                    flags.calendar = flags.calendar_arg.as_deref().and_then(parse_day);
                }
                a if a
                    .get(..7)
                    .is_some_and(|s| s.eq_ignore_ascii_case("mailto:")) =>
                {
                    flags.mailto = Some(arg);
                }
                _ => {}
            }
        }
        flags
    }

    /// Starts without a window: login start, or just a mail check.
    pub fn without_window(&self) -> bool {
        (self.hidden || self.refresh || self.quit)
            && self.mailto.is_none()
            && !self.compose
            && self.open.is_none()
            && self.calendar.is_none()
    }
}

fn parse_day(text: &str) -> Option<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
}

/// Action sent to an already running instance by a hidden start: it has
/// nothing to show, so the running instance ignores it.
pub(super) const HIDDEN_ACTION: &str = "background";
/// Action sent to an already running instance for a new message, with a
/// `mailto:` link as its argument when there is one.
pub(super) const COMPOSE_ACTION: &str = "compose";
/// Action to show a message; its id is the argument.
pub(super) const OPEN_ACTION: &str = "open";
/// Action to show the calendar on a day; the day (YYYY-MM-DD) is the
/// argument.
pub(super) const CALENDAR_ACTION: &str = "calendar";
/// Action to check for new mail.
pub(super) const REFRESH_ACTION: &str = "refresh";
/// Action to quit, background checks included.
pub(super) const QUIT_ACTION: &str = "quit";

impl cosmic::app::CosmicFlags for Flags {
    type SubCommand = &'static str;
    type Args = Vec<String>;

    fn action(&self) -> Option<&Self::SubCommand> {
        if self.quit {
            Some(&QUIT_ACTION)
        } else if self.mailto.is_some() || self.compose {
            Some(&COMPOSE_ACTION)
        } else if self.open.is_some() {
            Some(&OPEN_ACTION)
        } else if self.calendar.is_some() {
            Some(&CALENDAR_ACTION)
        } else if self.refresh {
            Some(&REFRESH_ACTION)
        } else {
            self.hidden.then_some(&HIDDEN_ACTION)
        }
    }

    fn args(&self) -> Vec<&str> {
        match (&self.mailto, &self.open_arg, &self.calendar_arg) {
            (Some(url), ..) => vec![url.as_str()],
            (None, Some(id), _) if !self.compose => vec![id.as_str()],
            (None, None, Some(day)) if !self.compose && self.calendar.is_some() => {
                vec![day.as_str()]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn command_line_flags() {
        use cosmic::app::CosmicFlags;
        let parse = |args: &[&str]| super::Flags::from_args(args.iter().map(|a| a.to_string()));
        let open = parse(&["--open", "42"]);
        assert_eq!(open.open, Some(42));
        assert_eq!(open.action(), Some(&"open"));
        assert_eq!(open.args(), ["42"]);
        assert!(!open.without_window());
        let refresh = parse(&["--refresh"]);
        assert!(refresh.without_window());
        assert_eq!(refresh.action(), Some(&"refresh"));
        let compose = parse(&["--compose"]);
        assert_eq!(compose.action(), Some(&"compose"));
        assert!(compose.args().is_empty());
        let mailto = parse(&["MAILTO:a@b.org"]);
        assert_eq!(mailto.args(), ["MAILTO:a@b.org"]);
        assert!(parse(&["--background"]).without_window());
        let quit = parse(&["--quit"]);
        assert!(quit.without_window());
        assert_eq!(quit.action(), Some(&"quit"));
        assert_eq!(parse(&[]).action(), None);
        let day = parse(&["--calendar", "2026-12-14"]);
        assert_eq!(day.calendar, chrono::NaiveDate::from_ymd_opt(2026, 12, 14));
        assert_eq!(day.action(), Some(&"calendar"));
        assert_eq!(day.args(), ["2026-12-14"]);
        assert!(!day.without_window());
        assert_eq!(parse(&["--calendar", "soon"]).action(), None);
    }
}
