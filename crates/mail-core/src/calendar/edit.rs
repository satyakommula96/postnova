// SPDX-License-Identifier: GPL-3.0-only

//! Writing events: a new one, a change to an event (or to one occurrence
//! of a recurring one), and taking one occurrence out. Changes rewrite
//! only what the editor shows (times, title, place, notes, reminders,
//! repeat); attendees, the organizer, conference links and everything
//! else the event carries stay as they were.
//!
//! Times are written in UTC, but a recurring event's in the computer's
//! time zone (by its IANA name), so a weekly 9:00 meeting stays at 9:00
//! across summer time.

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};

use super::{Anchor, Line, When, address, anchor, escape, fold, instant, time, unfold, zones};
use crate::models::Address;

/// What the editor gives for an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub summary: String,
    pub location: String,
    pub description: String,
    /// A whole day (`When::Day`) or a moment.
    pub start: When,
    /// For whole days, the day after the last.
    pub end: When,
    /// Minutes before the start; `None` leaves the reminders as they are,
    /// `Some(None)` takes them out.
    pub alarm: Option<Option<i64>>,
    /// `None` leaves the repeat as it is.
    pub repeat: Option<Option<Repeat>>,
    /// The people invited; `None` leaves them as they are, an empty list
    /// makes it a meeting no more. Their answers so far are kept.
    pub guests: Option<Vec<Address>>,
    /// Who invites them: the account's owner.
    pub organizer: Option<Address>,
}

/// The repeats the editor offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeat {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl Repeat {
    pub const ALL: [Repeat; 4] = [Self::Daily, Self::Weekly, Self::Monthly, Self::Yearly];

    fn freq(self) -> &'static str {
        match self {
            Self::Daily => "DAILY",
            Self::Weekly => "WEEKLY",
            Self::Monthly => "MONTHLY",
            Self::Yearly => "YEARLY",
        }
    }

    /// The repeat a rule is, when it is one of these plainly (no end,
    /// no interval, no particular days).
    pub fn of(rrule: &str) -> Option<Self> {
        let mut freq = None;
        for part in rrule.split(';') {
            let (key, value) = part.split_once('=')?;
            match key.trim().to_ascii_uppercase().as_str() {
                "FREQ" => {
                    freq = Self::ALL
                        .into_iter()
                        .find(|r| r.freq().eq_ignore_ascii_case(value.trim()));
                }
                "INTERVAL" if value.trim() == "1" => {}
                "WKST" => {}
                _ => return None,
            }
        }
        freq
    }
}

/// Which events a change to a recurring event is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// This occurrence alone.
    One,
    /// Every occurrence.
    All,
}

/// A new, unique UID.
pub fn new_uid() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 16];
    // Without randomness, the time keeps it unique enough.
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        bytes[..8].copy_from_slice(&nanos.to_be_bytes());
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}@postnova")
}

/// The computer's time zone by its IANA name (`Asia/Kolkata`).
fn local_zone() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if tz.contains('/') && !tz.starts_with('/') {
            return Some(tz.to_owned());
        }
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let target = target.to_string_lossy();
    let (_, name) = target.split_once("zoneinfo/")?;
    Some(name.to_owned())
}

/// A VTIMEZONE for the zone `id`, from its offsets (seconds east of UTC,
/// at a moment) over `year`: one part without summer time, or standard and
/// daylight parts that recur as this year's switches do (the nth or last
/// weekday of their month).
fn vtimezone(id: &str, year: i32, offset_at: impl Fn(DateTime<Utc>) -> i32) -> Vec<String> {
    use chrono::{Datelike, TimeZone, Weekday};
    let format_offset = |seconds: i32| {
        let sign = if seconds < 0 { '-' } else { '+' };
        let minutes = seconds.abs() / 60;
        format!("{sign}{:02}{:02}", minutes / 60, minutes % 60)
    };
    let midnight =
        |day: NaiveDate| Utc.from_utc_datetime(&day.and_hms_opt(0, 0, 0).unwrap_or_default());
    let mut lines = vec!["BEGIN:VTIMEZONE".to_owned(), format!("TZID:{id}")];
    let mut switches = Vec::new();
    if let Some(first) = NaiveDate::from_ymd_opt(year, 1, 1) {
        let mut day = first;
        while day.year() == year {
            let next = day + Duration::days(1);
            let (before, after) = (offset_at(midnight(day)), offset_at(midnight(next)));
            if before != after {
                // The moment of the switch, to the quarter hour.
                let mut t = midnight(day);
                while offset_at(t) == before && t < midnight(next) {
                    t += Duration::minutes(15);
                }
                let local = (t + Duration::seconds(before.into())).naive_utc();
                switches.push((local, before, after));
            }
            day = next;
        }
    }
    if switches.len() != 2 {
        let offset = offset_at(midnight(
            NaiveDate::from_ymd_opt(year, 1, 1).unwrap_or_default(),
        ));
        lines.extend([
            "BEGIN:STANDARD".to_owned(),
            "DTSTART:19700101T000000".to_owned(),
            format!("TZOFFSETFROM:{}", format_offset(offset)),
            format!("TZOFFSETTO:{}", format_offset(offset)),
            "END:STANDARD".to_owned(),
        ]);
    } else {
        for (local, before, after) in switches {
            let part = if after > before {
                "DAYLIGHT"
            } else {
                "STANDARD"
            };
            let date = local.date();
            let weekday = date.weekday();
            let last = (date + Duration::days(7)).month() != date.month();
            let nth = if last {
                -1
            } else {
                ((date.day() - 1) / 7 + 1) as i32
            };
            let byday = match weekday {
                Weekday::Mon => "MO",
                Weekday::Tue => "TU",
                Weekday::Wed => "WE",
                Weekday::Thu => "TH",
                Weekday::Fri => "FR",
                Weekday::Sat => "SA",
                Weekday::Sun => "SU",
            };
            // The same switch in 1970, as its first occurrence.
            let first = (1..=31)
                .filter_map(|d| NaiveDate::from_ymd_opt(1970, date.month(), d))
                .filter(|d| d.weekday() == weekday)
                .collect::<Vec<_>>();
            let first = if nth < 0 {
                first.last()
            } else {
                // 1 for the first; 0 names none.
                usize::try_from(nth)
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| first.get(i))
            };
            let Some(first) = first else { continue };
            lines.extend([
                format!("BEGIN:{part}"),
                format!(
                    "DTSTART:{}",
                    first.and_time(local.time()).format("%Y%m%dT%H%M%S")
                ),
                format!(
                    "RRULE:FREQ=YEARLY;BYMONTH={};BYDAY={nth}{byday}",
                    date.month()
                ),
                format!("TZOFFSETFROM:{}", format_offset(before)),
                format!("TZOFFSETTO:{}", format_offset(after)),
                format!("END:{part}"),
            ]);
        }
    }
    lines.push("END:VTIMEZONE".to_owned());
    lines
}

/// The computer's zone as a VTIMEZONE.
fn local_vtimezone(id: &str) -> Vec<String> {
    use chrono::{Datelike, Offset, TimeZone};
    vtimezone(id, Local::now().year(), |t| {
        Local
            .offset_from_utc_datetime(&t.naive_utc())
            .fix()
            .local_minus_utc()
    })
}

fn stamp(now: DateTime<Utc>) -> String {
    now.format("%Y%m%dT%H%M%SZ").to_string()
}

/// A DTSTART-like line for `when`: whole days as dates, moments in UTC
/// or, given a zone, as its local time.
fn when_line(name: &str, when: &When, zone: Option<&str>) -> String {
    match when {
        When::Day(d) => format!("{name};VALUE=DATE:{}", d.format("%Y%m%d")),
        When::At(t) => match zone {
            Some(zone) => format!(
                "{name};TZID={zone}:{}",
                t.with_timezone(&Local).format("%Y%m%dT%H%M%S")
            ),
            None => format!("{name}:{}", stamp(*t)),
        },
        When::Unzoned(t) => format!("{name}:{}", t.format("%Y%m%dT%H%M%S")),
    }
}

fn alarm_lines(minutes: i64) -> Vec<String> {
    let trigger = match minutes {
        0 => "PT0S".to_owned(),
        m if m % 1440 == 0 => format!("-P{}D", m / 1440),
        m => format!("-PT{m}M"),
    };
    vec![
        "BEGIN:VALARM".into(),
        "ACTION:DISPLAY".into(),
        "DESCRIPTION:Reminder".into(),
        format!("TRIGGER:{trigger}"),
        "END:VALARM".into(),
    ]
}

/// The lines for what the editor gives.
fn content_lines(draft: &Draft, start: &When, end: &When, zone: Option<&str>) -> Vec<String> {
    let mut lines = vec![
        when_line("DTSTART", start, zone),
        when_line("DTEND", end, zone),
        format!("SUMMARY:{}", escape(draft.summary.trim())),
    ];
    if !draft.location.trim().is_empty() {
        lines.push(format!("LOCATION:{}", escape(draft.location.trim())));
    }
    if !draft.description.trim().is_empty() {
        lines.push(format!("DESCRIPTION:{}", escape(draft.description.trim())));
    }
    lines
}

/// A CN parameter, quoted when it must be.
fn cn(address: &Address) -> String {
    match address
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        Some(name) => {
            let name = name.replace('"', "'");
            if name.contains([',', ';', ':']) {
                format!(";CN=\"{name}\"")
            } else {
                format!(";CN={name}")
            }
        }
        None => String::new(),
    }
}

/// ORGANIZER and ATTENDEE lines for `guests` invited by `organizer`,
/// reusing the lines of `existing` people (with their answers).
fn people_lines(existing: &[&Line], organizer: &Address, guests: &[Address]) -> Vec<String> {
    if guests.is_empty() {
        return Vec::new();
    }
    let line_of = |name: &str, email: &str| {
        existing.iter().find(|l| {
            l.name == name && address(l).is_some_and(|a| a.email.eq_ignore_ascii_case(email))
        })
    };
    let mut lines = vec![
        existing.iter().find(|l| l.name == "ORGANIZER").map_or_else(
            || format!("ORGANIZER{}:mailto:{}", cn(organizer), organizer.email),
            |l| l.raw.clone(),
        ),
        line_of("ATTENDEE", &organizer.email).map_or_else(
            || {
                format!(
                    "ATTENDEE{};ROLE=CHAIR;PARTSTAT=ACCEPTED:mailto:{}",
                    cn(organizer),
                    organizer.email
                )
            },
            |l| l.raw.clone(),
        ),
    ];
    let mut seen = vec![organizer.email.to_lowercase()];
    for guest in guests {
        if seen.contains(&guest.email.to_lowercase()) {
            continue;
        }
        seen.push(guest.email.to_lowercase());
        lines.push(line_of("ATTENDEE", &guest.email).map_or_else(
            || {
                format!(
                    "ATTENDEE{};ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{}",
                    cn(guest),
                    guest.email
                )
            },
            |l| l.raw.clone(),
        ));
    }
    lines
}

fn document(events: Vec<String>) -> String {
    let mut out = String::new();
    for line in events {
        out.push_str(&fold(&line));
        out.push_str("\r\n");
    }
    out
}

/// A calendar object with one new event.
pub fn new_event(uid: &str, draft: &Draft, now: DateTime<Utc>) -> String {
    let repeat = draft.repeat.flatten();
    let zone = repeat.and_then(|_| local_zone());
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        "PRODID:-//Postnova//Calendar//EN".to_owned(),
    ];
    if let Some(zone) = &zone {
        lines.extend(local_vtimezone(zone));
    }
    lines.extend([
        "BEGIN:VEVENT".to_owned(),
        format!("UID:{uid}"),
        format!("DTSTAMP:{}", stamp(now)),
        format!("CREATED:{}", stamp(now)),
        format!("LAST-MODIFIED:{}", stamp(now)),
        "SEQUENCE:0".to_owned(),
    ]);
    lines.extend(content_lines(
        draft,
        &draft.start,
        &draft.end,
        zone.as_deref(),
    ));
    if let Some(repeat) = repeat {
        lines.push(format!("RRULE:FREQ={}", repeat.freq()));
    }
    if let (Some(guests), Some(organizer)) = (&draft.guests, &draft.organizer) {
        lines.extend(people_lines(&[], organizer, guests));
    }
    if let Some(Some(minutes)) = draft.alarm {
        lines.extend(alarm_lines(minutes));
    }
    lines.extend(["END:VEVENT".to_owned(), "END:VCALENDAR".to_owned()]);
    document(lines)
}

/// One VEVENT of a calendar object: where it is, and which occurrence it
/// replaces (`None` for the event itself).
struct Block {
    begin: usize,
    end: usize,
    uid: String,
    recurrence: Option<DateTime<Utc>>,
}

/// The VEVENTs of a calendar object (not nested ones).
fn blocks(lines: &[Line]) -> Vec<Block> {
    let zones = zones(lines);
    let mut found = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = &lines[i];
        if line.name == "BEGIN" && line.value.eq_ignore_ascii_case("VEVENT") {
            let mut depth = 0;
            let mut block = Block {
                begin: i,
                end: i,
                uid: String::new(),
                recurrence: None,
            };
            for (j, line) in lines.iter().enumerate().skip(i + 1) {
                match line.name.as_str() {
                    "BEGIN" => depth += 1,
                    "END" if depth == 0 => {
                        block.end = j;
                        break;
                    }
                    "END" => depth -= 1,
                    "UID" if depth == 0 => block.uid = line.value.trim().to_owned(),
                    "RECURRENCE-ID" if depth == 0 => {
                        block.recurrence = time(line, &zones).map(|w| instant(&w));
                    }
                    _ => {}
                }
            }
            i = block.end.max(i) + 1;
            found.push(block);
        } else {
            i += 1;
        }
    }
    found
}

/// The event's own line `name` (not one inside its alarms).
fn own<'a>(lines: &'a [Line], block: &Block, name: &str) -> Option<&'a Line> {
    let mut depth = 0;
    for line in &lines[block.begin + 1..block.end] {
        match line.name.as_str() {
            "BEGIN" => depth += 1,
            "END" => depth -= 1,
            n if depth == 0 && n == name => return Some(line),
            _ => {}
        }
    }
    None
}

/// What a rewritten block keeps and gets.
struct Rewrite<'a> {
    /// Its own lines with these names are left out.
    drop: &'a [&'a str],
    /// Its VALARMs are left out.
    drop_alarms: bool,
    /// Lines added after its own.
    add: Vec<String>,
    /// Its people, when the draft changes them.
    people: Option<&'a Draft>,
}

/// Lines a change replaces in any event.
const CHANGED: [&str; 9] = [
    "DTSTART",
    "DTEND",
    "DURATION",
    "SUMMARY",
    "LOCATION",
    "DESCRIPTION",
    "DTSTAMP",
    "LAST-MODIFIED",
    "SEQUENCE",
];

fn rewrite(lines: &[Line], block: &Block, how: &Rewrite<'_>) -> Vec<String> {
    let people = how.people.and_then(|draft| {
        let guests = draft.guests.as_ref()?;
        let existing: Vec<&Line> = lines[block.begin + 1..block.end]
            .iter()
            .filter(|l| matches!(l.name.as_str(), "ORGANIZER" | "ATTENDEE"))
            .collect();
        // Without an organizer of its own, the account's owner invites.
        let organizer = existing
            .iter()
            .find(|l| l.name == "ORGANIZER")
            .and_then(|l| address(l))
            .or_else(|| draft.organizer.clone())?;
        Some(people_lines(&existing, &organizer, guests))
    });
    let mut out = vec![lines[block.begin].raw.clone()];
    let mut depth = 0;
    let mut skipping = false;
    for line in &lines[block.begin + 1..block.end] {
        match line.name.as_str() {
            "BEGIN" => {
                if depth == 0 {
                    skipping = how.drop_alarms && line.value.eq_ignore_ascii_case("VALARM");
                }
                depth += 1;
            }
            "END" => {
                depth -= 1;
                if depth == 0 && skipping {
                    skipping = false;
                    continue;
                }
            }
            n if depth == 0 && how.drop.contains(&n) => continue,
            "ORGANIZER" | "ATTENDEE" if depth == 0 && people.is_some() => continue,
            _ => {}
        }
        if !skipping {
            out.push(line.raw.clone());
        }
    }
    out.extend(how.add.iter().cloned());
    out.extend(people.into_iter().flatten());
    out.push(lines[block.end].raw.clone());
    out
}

/// Header lines every change adds: the next SEQUENCE and new stamps.
fn stamps(lines: &[Line], block: &Block, now: DateTime<Utc>) -> Vec<String> {
    let sequence: u32 = own(lines, block, "SEQUENCE")
        .and_then(|l| l.value.trim().parse().ok())
        .unwrap_or(0);
    vec![
        format!("SEQUENCE:{}", sequence + 1),
        format!("DTSTAMP:{}", stamp(now)),
        format!("LAST-MODIFIED:{}", stamp(now)),
    ]
}

/// An occurrence of the recurring event whose DTSTART is `start`, written
/// as that line writes times (its zone, or whole days), as RFC 5545 asks
/// of RECURRENCE-ID and EXDATE.
fn occurrence_line(name: &str, start: &Line, zones: &[super::Zone], at: DateTime<Utc>) -> String {
    if let Some(first) = anchor(start, zones) {
        let near = at.with_timezone(&Utc).date_naive();
        for day in [near - Duration::days(1), near, near + Duration::days(1)] {
            if instant(&first.on(day)) != at {
                continue;
            }
            return match &first {
                Anchor::Day(_) => format!("{name};VALUE=DATE:{}", day.format("%Y%m%d")),
                Anchor::Utc(t) => {
                    format!("{name}:{}Z", day.and_time(t.time()).format("%Y%m%dT%H%M%S"))
                }
                Anchor::Zoned(t, zone) => format!(
                    "{name};TZID={}:{}",
                    zone.id,
                    day.and_time(t.time()).format("%Y%m%dT%H%M%S")
                ),
                Anchor::Floating(t) => {
                    format!("{name}:{}", day.and_time(t.time()).format("%Y%m%dT%H%M%S"))
                }
            };
        }
    }
    format!("{name}:{}", stamp(at))
}

/// `when` moved by `delta`, as `like` (whole days or a moment).
fn moved(when: &When, delta: Duration, like: &When) -> When {
    let at = instant(when) + delta;
    match like {
        When::Day(_) => When::Day(at.with_timezone(&Local).date_naive()),
        _ => When::At(at),
    }
}

fn length(start: &When, end: &When) -> Duration {
    match (start, end) {
        (When::Day(a), When::Day(b)) => Duration::days((*b - *a).num_days().max(1)),
        _ => (instant(end) - instant(start)).max(Duration::zero()),
    }
}

fn after(start: &When, length: Duration) -> When {
    match start {
        When::Day(d) => When::Day(*d + Duration::days(length.num_days().max(1))),
        When::At(t) => When::At(*t + length),
        When::Unzoned(t) => When::Unzoned(*t + length),
    }
}

/// The calendar object `ics` with the event `uid` changed as `draft`
/// says. `occurrence` is which occurrence was edited (for a recurring
/// event), `shown` the start it was shown with. `None` when the event is
/// not in it.
pub fn edit(
    ics: &str,
    uid: &str,
    occurrence: Option<DateTime<Utc>>,
    shown: &When,
    scope: Scope,
    draft: &Draft,
    now: DateTime<Utc>,
) -> Option<String> {
    let lines = unfold(ics);
    let zones = zones(&lines);
    let all = blocks(&lines);
    let mine: Vec<&Block> = all.iter().filter(|b| b.uid == uid).collect();
    let master = mine.iter().find(|b| b.recurrence.is_none()).copied();
    let recurring = master
        .is_some_and(|m| own(&lines, m, "RRULE").is_some() || own(&lines, m, "RDATE").is_some());
    let alarm_add = |add: &mut Vec<String>| {
        if let Some(Some(minutes)) = draft.alarm {
            add.extend(alarm_lines(minutes));
        }
    };

    // The blocks replaced, and what replaces them.
    let mut replace: Vec<(usize, Vec<String>)> = Vec::new();
    let mut remove: Vec<usize> = Vec::new();
    let mut append: Vec<String> = Vec::new();
    // The zone a recurring event is now written in, to describe.
    let mut zone_written: Option<String> = None;

    match (occurrence, recurring, scope) {
        // One occurrence: its own block, new or changed.
        (Some(at), true, Scope::One) => {
            let master = master?;
            let mut add = stamps(&lines, master, now);
            add.extend(content_lines(draft, &draft.start, &draft.end, None));
            alarm_add(&mut add);
            match mine.iter().find(|b| b.recurrence == Some(at)) {
                Some(block) => {
                    let how = Rewrite {
                        drop: &CHANGED,
                        drop_alarms: draft.alarm.is_some(),
                        add,
                        people: Some(draft),
                    };
                    replace.push((block.begin, rewrite(&lines, block, &how)));
                }
                None => {
                    let start = own(&lines, master, "DTSTART")?;
                    add.push(occurrence_line("RECURRENCE-ID", start, &zones, at));
                    let mut drop = CHANGED.to_vec();
                    drop.extend(["RRULE", "RDATE", "EXDATE", "RECURRENCE-ID"]);
                    let how = Rewrite {
                        drop: &drop,
                        drop_alarms: draft.alarm.is_some(),
                        add,
                        people: Some(draft),
                    };
                    append = rewrite(&lines, master, &how);
                }
            }
        }
        // Every occurrence: the event itself, moved as the one edited.
        (_, true, Scope::All) => {
            let master = master?;
            let start_line = own(&lines, master, "DTSTART")?;
            let first = time(start_line, &zones)?;
            let delta = instant(&draft.start) - instant(shown);
            let start = moved(&first, delta, &draft.start);
            let end = after(&start, length(&draft.start, &draft.end));
            let repeat = match draft.repeat {
                Some(r) => r,
                None => own(&lines, master, "RRULE").and_then(|l| Repeat::of(&l.value)),
            };
            let rule_changed = draft.repeat.is_some()
                && draft.repeat.flatten()
                    != own(&lines, master, "RRULE").and_then(|l| Repeat::of(&l.value));
            let zone = repeat.and_then(|_| local_zone());
            zone_written.clone_from(&zone);
            let mut add = stamps(&lines, master, now);
            add.extend(content_lines(draft, &start, &end, zone.as_deref()));
            let mut drop = CHANGED.to_vec();
            let moved_in_time = delta != Duration::zero();
            // Dates added one by one (RDATE) keep it a series, unless it
            // was made not to repeat.
            let invite = super::Invite::parse_at(&lines, master.begin)?;
            let series =
                repeat.is_some() || (draft.repeat != Some(None) && !invite.rdates.is_empty());
            if rule_changed {
                drop.push("RRULE");
                if let Some(repeat) = repeat {
                    add.push(format!("RRULE:FREQ={}", repeat.freq()));
                }
            }
            if moved_in_time || !series {
                // Left-out and added occurrences move with the rest.
                drop.extend(["EXDATE", "RDATE"]);
                if series {
                    for exdate in &invite.exdates {
                        let gone = moved(exdate, delta, &start);
                        add.push(when_line("EXDATE", &gone, zone.as_deref()));
                    }
                    for rdate in &invite.rdates {
                        let extra = moved(rdate, delta, &start);
                        add.push(when_line("RDATE", &extra, zone.as_deref()));
                    }
                }
            }
            alarm_add(&mut add);
            let how = Rewrite {
                drop: &drop,
                drop_alarms: draft.alarm.is_some(),
                add,
                people: Some(draft),
            };
            replace.push((master.begin, rewrite(&lines, master, &how)));
            // Changed occurrences no longer match a moved or ended series.
            if moved_in_time || !series {
                remove.extend(
                    mine.iter()
                        .filter(|b| b.recurrence.is_some())
                        .map(|b| b.begin),
                );
            }
        }
        // A single event (or an occurrence without its series here).
        _ => {
            let block = master.or_else(|| mine.first().copied())?;
            let repeat = draft.repeat.flatten();
            let zone = repeat.and_then(|_| local_zone());
            zone_written.clone_from(&zone);
            let mut add = stamps(&lines, block, now);
            add.extend(content_lines(
                draft,
                &draft.start,
                &draft.end,
                zone.as_deref(),
            ));
            let mut drop = CHANGED.to_vec();
            if block.recurrence.is_none() && draft.repeat.is_some() {
                drop.push("RRULE");
                if let Some(repeat) = repeat {
                    add.push(format!("RRULE:FREQ={}", repeat.freq()));
                }
            }
            alarm_add(&mut add);
            let how = Rewrite {
                drop: &drop,
                drop_alarms: draft.alarm.is_some(),
                add,
                people: Some(draft),
            };
            replace.push((block.begin, rewrite(&lines, block, &how)));
        }
    }
    // A zone the object does not describe yet.
    let described = |id: &str| zones.iter().any(|z| z.id == id);
    let timezone = zone_written
        .filter(|z| !described(z))
        .map(|z| local_vtimezone(&z))
        .unwrap_or_default();
    Some(assemble(&lines, &all, &replace, &remove, append, timezone))
}

/// The calendar object `ics` without one occurrence of the recurring
/// event `uid` (an EXDATE, and its changed copy gone). `None` when the
/// event is not in it.
pub fn remove_occurrence(
    ics: &str,
    uid: &str,
    occurrence: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<String> {
    let lines = unfold(ics);
    let zones = zones(&lines);
    let all = blocks(&lines);
    let master = all
        .iter()
        .find(|b| b.uid == uid && b.recurrence.is_none())?;
    let start = own(&lines, master, "DTSTART")?;
    let mut add = stamps(&lines, master, now);
    add.push(occurrence_line("EXDATE", start, &zones, occurrence));
    let how = Rewrite {
        drop: &["DTSTAMP", "LAST-MODIFIED", "SEQUENCE"],
        drop_alarms: false,
        add,
        people: None,
    };
    let replace = vec![(master.begin, rewrite(&lines, master, &how))];
    let remove: Vec<usize> = all
        .iter()
        .filter(|b| b.uid == uid && b.recurrence == Some(occurrence))
        .map(|b| b.begin)
        .collect();
    Some(assemble(
        &lines,
        &all,
        &replace,
        &remove,
        Vec::new(),
        Vec::new(),
    ))
}

/// The object again, with blocks replaced or removed and a new one
/// added after the last.
fn assemble(
    lines: &[Line],
    blocks: &[Block],
    replace: &[(usize, Vec<String>)],
    remove: &[usize],
    append: Vec<String>,
    timezone: Vec<String>,
) -> String {
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + append.len());
    let last_end = blocks.iter().map(|b| b.end).max();
    let first_begin = blocks.iter().map(|b| b.begin).min();
    let mut i = 0;
    while i < lines.len() {
        if Some(i) == first_begin {
            out.extend(timezone.iter().cloned());
        }
        if let Some(block) = blocks.iter().find(|b| b.begin == i) {
            if let Some((_, new)) = replace.iter().find(|(at, _)| *at == i) {
                out.extend(new.iter().cloned());
            } else if !remove.contains(&i) {
                out.extend(lines[block.begin..=block.end].iter().map(|l| l.raw.clone()));
            }
            if Some(block.end) == last_end {
                out.extend(append.iter().cloned());
            }
            i = block.end + 1;
        } else {
            out.push(lines[i].raw.clone());
            i += 1;
        }
    }
    document(out)
}

/// The calendar object as a message to its guests (RFC 5546): a
/// `REQUEST` (an invitation or an update) or a `CANCEL`.
pub fn itip(ics: &str, method: &str) -> String {
    let cancel = method.eq_ignore_ascii_case("CANCEL");
    let mut out = Vec::new();
    let mut depth = 0;
    for line in unfold(ics) {
        match line.name.as_str() {
            "METHOD" => continue,
            "BEGIN" => {
                depth += 1;
                out.push(line.raw.clone());
                if depth == 1 && line.value.eq_ignore_ascii_case("VCALENDAR") {
                    out.push(format!("METHOD:{method}"));
                }
                continue;
            }
            "END" => {
                if cancel && depth == 2 && line.value.eq_ignore_ascii_case("VEVENT") {
                    out.push("STATUS:CANCELLED".to_owned());
                }
                depth -= 1;
            }
            "STATUS" if cancel && depth == 2 => continue,
            _ => {}
        }
        out.push(line.raw.clone());
    }
    document(out)
}

/// The whole days from `first` to `last`, as a draft's start and end.
pub fn days(first: NaiveDate, last: NaiveDate) -> (When, When) {
    (
        When::Day(first),
        When::Day(last.max(first) + Duration::days(1)),
    )
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::super::{Invite, PartStat};
    use super::*;

    fn at(d: u32, h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, d, h, m, 0).unwrap()
    }

    fn draft(start: When, end: When) -> Draft {
        Draft {
            summary: "Plan, review; ship".into(),
            location: "Room 4".into(),
            description: "First line\nsecond".into(),
            start,
            end,
            alarm: Some(Some(10)),
            repeat: Some(None),
            guests: None,
            organizer: None,
        }
    }

    #[test]
    fn a_new_event_reads_back_as_written() {
        let d = draft(When::At(at(14, 9, 0)), When::At(at(14, 9, 30)));
        let ics = new_event("u1@postnova", &d, at(9, 0, 0));
        let e = Invite::parse(&ics).unwrap();
        assert_eq!(e.uid, "u1@postnova");
        assert_eq!(e.summary, "Plan, review; ship");
        assert_eq!(e.location.as_deref(), Some("Room 4"));
        assert_eq!(e.description.as_deref(), Some("First line\nsecond"));
        assert_eq!((e.start, e.end), (Some(d.start), Some(d.end)));
        assert_eq!(e.alarms, [10]);
        assert!(e.rrule.is_none());

        let day = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        let (start, end) = days(day, day);
        let mut d = draft(start, end);
        d.repeat = Some(Some(Repeat::Yearly));
        d.alarm = Some(None);
        let e = Invite::parse(&new_event("u2", &d, at(9, 0, 0))).unwrap();
        assert_eq!(e.start, Some(When::Day(day)));
        assert_eq!(e.end, Some(When::Day(day + Duration::days(1))));
        assert_eq!(e.rrule.as_deref(), Some("FREQ=YEARLY"));
        assert!(e.alarms.is_empty());
    }

    const SERIES: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\n\
        DTSTART:20261207T090000Z\r\nDTEND:20261207T093000Z\r\nRRULE:FREQ=DAILY\r\n\
        SUMMARY:Standup\r\nSEQUENCE:2\r\nATTENDEE;CN=Ada:mailto:ada@example.org\r\n\
        BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261209T090000Z\r\n\
        DTSTART:20261209T100000Z\r\nDTEND:20261209T103000Z\r\nSUMMARY:Standup (late)\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    fn occurrences(ics: &str) -> Vec<(DateTime<Utc>, String)> {
        let from = at(7, 0, 0);
        let to = at(12, 0, 0);
        let events = Invite::events(ics);
        let replaced: Vec<DateTime<Utc>> = events
            .iter()
            .filter_map(|e| e.recurrence_id.as_ref().map(instant))
            .collect();
        let mut found = Vec::new();
        for e in &events {
            if e.recurrence_id.is_some() {
                found.push((instant(&e.start.unwrap()), e.summary.clone()));
            } else if let Some(starts) = e.occurrences(from, to) {
                for s in starts {
                    let s = instant(&s);
                    if s >= from && s < to && !replaced.contains(&s) {
                        found.push((s, e.summary.clone()));
                    }
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn one_occurrence_changes_alone() {
        let mut d = draft(When::At(at(10, 11, 0)), When::At(at(10, 11, 30)));
        d.summary = "Standup moved".into();
        d.alarm = None;
        d.repeat = None;
        let ics = edit(
            SERIES,
            "s",
            Some(at(10, 9, 0)),
            &When::At(at(10, 9, 0)),
            Scope::One,
            &d,
            at(9, 0, 0),
        )
        .unwrap();
        assert_eq!(
            occurrences(&ics),
            [
                (at(7, 9, 0), "Standup".into()),
                (at(8, 9, 0), "Standup".into()),
                (at(9, 10, 0), "Standup (late)".into()),
                (at(10, 11, 0), "Standup moved".into()),
                (at(11, 9, 0), "Standup".into()),
            ]
        );
        // The guests and the reminder stay with the new occurrence.
        let moved = Invite::events(&ics).into_iter().last().unwrap();
        assert_eq!(moved.attendees.len(), 1);
        assert_eq!(moved.alarms, [5]);
        assert!(moved.rrule.is_none());
    }

    #[test]
    fn every_occurrence_moves_together() {
        // The 8th, moved from 9:00 to 9:15 for the whole series.
        let mut d = draft(When::At(at(8, 9, 15)), When::At(at(8, 10, 0)));
        d.alarm = None;
        d.repeat = None;
        let ics = edit(
            SERIES,
            "s",
            Some(at(8, 9, 0)),
            &When::At(at(8, 9, 0)),
            Scope::All,
            &d,
            at(9, 0, 0),
        )
        .unwrap();
        let found = occurrences(&ics);
        assert_eq!(found.len(), 5);
        assert_eq!(
            found[0].0.with_timezone(&Local).time(),
            at(7, 9, 15).with_timezone(&Local).time()
        );
        assert!(found.iter().all(|(_, s)| s == "Plan, review; ship"));
        let master = Invite::parse(&ics).unwrap();
        assert_eq!(master.sequence, 3);
        assert_eq!(master.rrule.as_deref(), Some("FREQ=DAILY"));
        assert_eq!(
            length(&master.start.unwrap(), &master.end.unwrap()),
            Duration::minutes(45)
        );
        assert_eq!(master.attendees.len(), 1);
    }

    #[test]
    fn dates_added_one_by_one_move_with_the_event() {
        let extra = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\n\
            DTSTART:20261207T090000Z\r\nDTEND:20261207T093000Z\r\n\
            RDATE:20261208T090000Z,20261210T090000Z\r\nSUMMARY:Review\r\n\
            END:VEVENT\r\nEND:VCALENDAR\r\n";
        // The 8th moved an hour later, for every date.
        let mut d = draft(When::At(at(8, 10, 0)), When::At(at(8, 10, 30)));
        d.repeat = None;
        let shown = When::At(at(8, 9, 0));
        let ics = edit(
            extra,
            "x",
            Some(at(8, 9, 0)),
            &shown,
            Scope::All,
            &d,
            at(9, 0, 0),
        )
        .unwrap();
        let days: Vec<(u32, u32)> = occurrences(&ics)
            .iter()
            .map(|(t, _)| (chrono::Datelike::day(t), chrono::Timelike::hour(t)))
            .collect();
        assert_eq!(days, [(7, 10), (8, 10), (10, 10)]);
        // Made not to repeat: the added dates go.
        d.repeat = Some(None);
        let shown = When::At(at(8, 10, 0));
        let ics = edit(
            &ics,
            "x",
            Some(at(8, 10, 0)),
            &shown,
            Scope::All,
            &d,
            at(9, 0, 0),
        )
        .unwrap();
        let once = Invite::parse(&ics).unwrap();
        assert!(once.rdates.is_empty() && once.rrule.is_none());
    }

    #[test]
    fn one_occurrence_goes_and_a_series_can_stop_repeating() {
        let ics = remove_occurrence(SERIES, "s", at(9, 9, 0), at(9, 0, 0)).unwrap();
        let days: Vec<u32> = occurrences(&ics)
            .iter()
            .map(|(t, _)| chrono::Datelike::day(t))
            .collect();
        assert_eq!(days, [7, 8, 10, 11]);
        assert!(ics.contains("EXDATE:20261209T090000Z"));

        let d = draft(When::At(at(7, 9, 0)), When::At(at(7, 9, 30)));
        let ics = edit(
            SERIES,
            "s",
            Some(at(7, 9, 0)),
            &When::At(at(7, 9, 0)),
            Scope::All,
            &d,
            at(9, 0, 0),
        )
        .unwrap();
        assert_eq!(Invite::events(&ics).len(), 1);
        assert!(Invite::parse(&ics).unwrap().rrule.is_none());
    }

    #[test]
    fn zones_with_and_without_summer_time() {
        use chrono::Datelike;
        // Central Europe: +01:00, +02:00 from the last Sunday of March at
        // 02:00 to the last Sunday of October at 03:00.
        let europe = |t: DateTime<Utc>| {
            let year = t.year();
            let last_sunday = |month| {
                (1..=31)
                    .filter_map(|d| NaiveDate::from_ymd_opt(year, month, d))
                    .rfind(|d| d.weekday() == chrono::Weekday::Sun)
                    .unwrap()
            };
            let summer = Utc.from_utc_datetime(&last_sunday(3).and_hms_opt(1, 0, 0).unwrap());
            let winter = Utc.from_utc_datetime(&last_sunday(10).and_hms_opt(1, 0, 0).unwrap());
            if t >= summer && t < winter {
                7200
            } else {
                3600
            }
        };
        let lines = vtimezone("Europe/Berlin", 2026, europe);
        let ics = format!(
            "BEGIN:VCALENDAR\r\n{}\r\nBEGIN:VEVENT\r\nUID:z\r\n\
             DTSTART;TZID=Europe/Berlin:20260715T090000\r\n\
             DTEND;TZID=Europe/Berlin:20261215T090000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            lines.join("\r\n")
        );
        assert!(ics.contains("RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU"));
        assert!(ics.contains("RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU"));
        let e = Invite::parse(&ics).unwrap();
        // 9:00 in summer is 7:00 UTC, in winter 8:00 UTC.
        assert_eq!(
            e.start,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 7, 15, 7, 0, 0).unwrap()
            ))
        );
        assert_eq!(
            e.end,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 12, 15, 8, 0, 0).unwrap()
            ))
        );

        let india = vtimezone("Asia/Kolkata", 2026, |_| 19800);
        assert_eq!(
            india,
            [
                "BEGIN:VTIMEZONE",
                "TZID:Asia/Kolkata",
                "BEGIN:STANDARD",
                "DTSTART:19700101T000000",
                "TZOFFSETFROM:+0530",
                "TZOFFSETTO:+0530",
                "END:STANDARD",
                "END:VTIMEZONE"
            ]
        );
    }

    #[test]
    fn guests_are_invited_and_keep_their_answers() {
        let me = Address {
            name: Some("Me, Myself".into()),
            email: "me@example.org".into(),
        };
        let guest = |email: &str| Address {
            name: None,
            email: email.into(),
        };
        let mut d = draft(When::At(at(14, 9, 0)), When::At(at(14, 10, 0)));
        d.organizer = Some(me.clone());
        d.guests = Some(vec![guest("ada@example.org"), guest("bob@example.org")]);
        let ics = new_event("g", &d, at(9, 0, 0));
        assert!(ics.contains("ORGANIZER;CN=\"Me, Myself\":mailto:me@example.org"));
        let e = Invite::parse(&ics).unwrap();
        assert_eq!(e.attendees.len(), 3);

        // Ada said yes; Bob is no longer invited, Carol is.
        let answered = ics.replace(
            "PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:ada",
            "PARTSTAT=ACCEPTED:mailto:ada",
        );
        d.guests = Some(vec![guest("ada@example.org"), guest("carol@example.org")]);
        d.alarm = None;
        d.repeat = None;
        let shown = When::At(at(14, 9, 0));
        let ics = edit(&answered, "g", None, &shown, Scope::All, &d, at(9, 0, 0)).unwrap();
        let e = Invite::parse(&ics).unwrap();
        let people: Vec<(String, PartStat)> = e
            .attendees
            .iter()
            .map(|a| (a.address.email.clone(), a.status))
            .collect();
        assert_eq!(
            people,
            [
                ("me@example.org".into(), PartStat::Accepted),
                ("ada@example.org".into(), PartStat::Accepted),
                ("carol@example.org".into(), PartStat::NeedsAction),
            ]
        );
        assert_eq!(e.organizer.unwrap().email, "me@example.org");

        // Sent to them: an invitation, then a cancellation.
        let request = itip(&ics, "REQUEST");
        assert!(request.contains("BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\n"));
        let cancel = itip(&ics, "CANCEL");
        assert!(Invite::parse(&cancel).unwrap().cancelled);

        // No guests left: an event of one's own again.
        d.guests = Some(Vec::new());
        let ics = edit(&ics, "g", None, &shown, Scope::All, &d, at(9, 0, 0)).unwrap();
        let e = Invite::parse(&ics).unwrap();
        assert!(e.attendees.is_empty() && e.organizer.is_none());
    }

    #[test]
    fn plain_repeats_only() {
        assert_eq!(Repeat::of("FREQ=WEEKLY"), Some(Repeat::Weekly));
        assert_eq!(
            Repeat::of("FREQ=WEEKLY;INTERVAL=1;WKST=MO"),
            Some(Repeat::Weekly)
        );
        assert_eq!(Repeat::of("FREQ=WEEKLY;BYDAY=MO,WE"), None);
        assert_eq!(Repeat::of("FREQ=DAILY;COUNT=5"), None);
    }
}
