//! Meeting invitations (iCalendar, RFC 5545) and replies to them (iTIP,
//! RFC 5546): just what an email client needs to show an invite and say
//! yes, maybe or no.

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::models::Address;

pub mod edit;

/// What the invitation asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    /// A new or updated meeting: answer it.
    Request,
    /// The organizer cancelled it.
    Cancel,
    /// An attendee answered (an invitation the user sent).
    Reply,
    /// Anything else (`PUBLISH`: just information).
    Other,
}

/// An attendee's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartStat {
    Accepted,
    Tentative,
    Declined,
    NeedsAction,
}

impl PartStat {
    pub fn as_ical(self) -> &'static str {
        match self {
            Self::Accepted => "ACCEPTED",
            Self::Tentative => "TENTATIVE",
            Self::Declined => "DECLINED",
            Self::NeedsAction => "NEEDS-ACTION",
        }
    }

    fn from_ical(s: &str) -> Self {
        match s.to_ascii_uppercase().as_str() {
            "ACCEPTED" => Self::Accepted,
            "TENTATIVE" => Self::Tentative,
            "DECLINED" => Self::Declined,
            _ => Self::NeedsAction,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attendee {
    pub address: Address,
    pub status: PartStat,
}

/// A point in time as the invitation gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum When {
    /// An exact moment.
    At(DateTime<Utc>),
    /// A time in a zone the invitation did not describe: shown as given.
    Unzoned(NaiveDateTime),
    /// A whole day.
    Day(NaiveDate),
}

impl When {
    /// In the computer's time zone, when known.
    pub fn local(&self) -> Option<DateTime<Local>> {
        match self {
            Self::At(t) => Some(t.with_timezone(&Local)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub method: Method,
    pub uid: String,
    pub sequence: u32,
    pub summary: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub start: Option<When>,
    pub end: Option<When>,
    pub organizer: Option<Address>,
    pub attendees: Vec<Attendee>,
    /// `STATUS:CANCELLED`: the event (or this occurrence) is off.
    #[serde(default)]
    pub cancelled: bool,
    /// The RRULE of a recurring event, as given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rrule: Option<String>,
    /// Occurrences left out of a recurring event (EXDATE).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exdates: Vec<When>,
    /// Occurrences added one by one (RDATE), besides the rule's or
    /// instead of one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rdates: Vec<When>,
    /// Which occurrence of a recurring event this one replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<When>,
    /// Its reminders: minutes before the start (VALARM triggers).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alarms: Vec<i64>,
    /// The address of its video meeting (Google Meet and the like).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conference: Option<String>,
    /// The first occurrence as written, for working out the others.
    #[serde(skip)]
    anchor: Option<Anchor>,
    /// The ORGANIZER line as received, repeated in replies.
    organizer_line: Option<String>,
    /// DTSTART and DTEND lines and the time zones they use, repeated in
    /// replies so the organizer's calendar matches them up.
    time_lines: Vec<String>,
    /// The iCalendar object as received, for the user's own calendar.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    source: String,
}

impl Invite {
    /// Reads the first event of an iCalendar object; `None` without one.
    pub fn parse(ics: &str) -> Option<Self> {
        let lines = unfold(ics);
        let begin = lines
            .iter()
            .position(|l| l.name == "BEGIN" && l.value.eq_ignore_ascii_case("VEVENT"))?;
        let mut invite = Self::parse_at(&lines, begin)?;
        invite.source = ics.to_owned();
        Some(invite)
    }

    /// Every event of an iCalendar object: a calendar's copy of an event
    /// with its exceptions, or the occurrences a server expanded.
    pub fn events(ics: &str) -> Vec<Self> {
        let lines = unfold(ics);
        lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.name == "BEGIN" && l.value.eq_ignore_ascii_case("VEVENT"))
            .filter_map(|(begin, _)| Self::parse_at(&lines, begin))
            .collect()
    }

    /// The event starting at line `begin` (its BEGIN:VEVENT).
    fn parse_at(lines: &[Line], begin: usize) -> Option<Self> {
        let method = lines
            .iter()
            .find(|l| l.name == "METHOD")
            .map_or(Method::Other, |l| {
                match l.value.to_ascii_uppercase().as_str() {
                    "REQUEST" => Method::Request,
                    "CANCEL" => Method::Cancel,
                    "REPLY" => Method::Reply,
                    _ => Method::Other,
                }
            });
        let zones = zones(lines);
        let mut invite = Invite {
            method,
            uid: String::new(),
            sequence: 0,
            summary: String::new(),
            location: None,
            description: None,
            start: None,
            end: None,
            organizer: None,
            attendees: Vec::new(),
            cancelled: false,
            rrule: None,
            exdates: Vec::new(),
            rdates: Vec::new(),
            recurrence_id: None,
            alarms: Vec::new(),
            conference: None,
            anchor: None,
            organizer_line: None,
            time_lines: Vec::new(),
            source: String::new(),
        };
        let mut depth = 0;
        // Inside a VALARM of the event's own.
        let mut in_alarm = false;
        let mut used_zones: Vec<String> = Vec::new();
        let mut duration = None;
        for line in &lines[begin + 1..] {
            match line.name.as_str() {
                "BEGIN" => {
                    in_alarm = depth == 0 && line.value.eq_ignore_ascii_case("VALARM");
                    depth += 1;
                }
                "END" if depth == 0 => break,
                "END" => {
                    depth -= 1;
                    in_alarm = false;
                }
                // A reminder a time before the start (not at a set time,
                // nor relative to the end).
                "TRIGGER" if in_alarm => {
                    if line
                        .param("VALUE")
                        .is_none_or(|v| v.eq_ignore_ascii_case("DURATION"))
                        && !line
                            .param("RELATED")
                            .is_some_and(|r| r.eq_ignore_ascii_case("END"))
                    {
                        let value = line.value.trim();
                        let (before, length) = match value.strip_prefix('-') {
                            Some(rest) => (true, parse_duration(rest)),
                            None => (false, parse_duration(value)),
                        };
                        if let Some(length) = length {
                            let minutes = length.num_minutes();
                            let minutes = if before { minutes } else { -minutes };
                            if !invite.alarms.contains(&minutes) {
                                invite.alarms.push(minutes);
                            }
                        }
                    }
                }
                // Other parts inside the event.
                _ if depth > 0 => {}
                // Google's Meet link, and the standard property (RFC 7986).
                "X-GOOGLE-CONFERENCE" | "CONFERENCE" | "X-MICROSOFT-SKYPETEAMSMEETINGURL"
                    if invite.conference.is_none() =>
                {
                    let link = line.value.trim();
                    if link.starts_with("https://") {
                        invite.conference = Some(link.to_owned());
                    }
                }
                "UID" => invite.uid = line.value.clone(),
                "SEQUENCE" => invite.sequence = line.value.trim().parse().unwrap_or(0),
                "SUMMARY" => invite.summary = unescape(&line.value),
                "LOCATION" => {
                    invite.location = Some(unescape(&line.value)).filter(|l| !l.trim().is_empty());
                }
                "DESCRIPTION" => invite.description = Some(unescape(&line.value)),
                "STATUS" => invite.cancelled = line.value.trim().eq_ignore_ascii_case("CANCELLED"),
                "RRULE" => invite.rrule = Some(line.value.trim().to_owned()),
                "EXDATE" | "RDATE" => {
                    // Several, comma-separated, sharing the line's TZID. A
                    // period (`VALUE=PERIOD`, start/end) counts by its start.
                    let period = line
                        .param("VALUE")
                        .is_some_and(|v| v.eq_ignore_ascii_case("PERIOD"));
                    for value in line.value.split(',') {
                        let value = value.split('/').next().unwrap_or_default();
                        let mut one = Line {
                            value: value.trim().to_owned(),
                            ..line.clone()
                        };
                        if period {
                            one.params.retain(|(k, _)| !k.eq_ignore_ascii_case("VALUE"));
                        }
                        let list = if line.name == "RDATE" {
                            &mut invite.rdates
                        } else {
                            &mut invite.exdates
                        };
                        list.extend(time(&one, &zones));
                    }
                }
                "RECURRENCE-ID" => invite.recurrence_id = time(line, &zones),
                "DURATION" => duration = parse_duration(&line.value),
                "DTSTART" | "DTEND" => {
                    let when = time(line, &zones);
                    if line.name == "DTSTART" {
                        invite.start = when;
                        invite.anchor = anchor(line, &zones);
                    } else {
                        invite.end = when;
                    }
                    if let Some(tz) = line.param("TZID") {
                        used_zones.push(tz.to_owned());
                    }
                    invite.time_lines.push(line.raw.clone());
                }
                "ORGANIZER" => {
                    invite.organizer = address(line);
                    invite.organizer_line = Some(line.raw.clone());
                }
                "ATTENDEE" => {
                    if let Some(address) = address(line) {
                        invite.attendees.push(Attendee {
                            address,
                            status: PartStat::from_ical(line.param("PARTSTAT").unwrap_or("")),
                        });
                    }
                }
                _ => {}
            }
        }
        // An end given as a length.
        if invite.end.is_none()
            && let (Some(start), Some(length)) = (invite.start, duration)
        {
            // None past the last date there can be.
            invite.end = match start {
                When::At(t) => t.checked_add_signed(length).map(When::At),
                When::Unzoned(t) => t.checked_add_signed(length).map(When::Unzoned),
                When::Day(d) => d.checked_add_signed(length).map(When::Day),
            };
        }
        // The time zone definitions the times refer to.
        for tz in used_zones {
            if let Some(block) = zone_block(lines, &tz) {
                invite.time_lines.splice(0..0, block);
            }
        }
        (!invite.uid.is_empty()).then_some(invite)
    }

    /// The attendee entry for one of `addresses` (the user's), if invited.
    pub fn attendee(&self, addresses: &[String]) -> Option<&Attendee> {
        self.attendees.iter().find(|a| {
            addresses
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&a.address.email))
        })
    }

    /// The iTIP REPLY telling the organizer `me` answered `status`.
    pub fn reply(&self, me: &Address, status: PartStat) -> String {
        let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
        // A line break (or other control character) in the name or
        // address would start a line of its own in the reply.
        let clean = |s: &str| s.chars().filter(|c| !c.is_control()).collect::<String>();
        let mut attendee = format!("ATTENDEE;PARTSTAT={}", status.as_ical());
        if let Some(name) = me.name.as_deref().map(clean).filter(|n| !n.is_empty()) {
            attendee.push_str(&format!(";CN=\"{}\"", name.replace('"', "")));
        }
        attendee.push_str(&format!(":mailto:{}", clean(&me.email)));
        let mut out = vec![
            "BEGIN:VCALENDAR".to_owned(),
            "PRODID:-//Postnova//EN".to_owned(),
            "VERSION:2.0".to_owned(),
            "METHOD:REPLY".to_owned(),
        ];
        let (zones, times): (Vec<&String>, Vec<&String>) = self
            .time_lines
            .iter()
            .partition(|l| !l.starts_with("DTSTART") && !l.starts_with("DTEND"));
        out.extend(zones.into_iter().cloned());
        out.push("BEGIN:VEVENT".to_owned());
        out.push(format!("UID:{}", self.uid));
        out.push(format!("SEQUENCE:{}", self.sequence));
        out.push(format!("DTSTAMP:{stamp}"));
        out.extend(times.into_iter().cloned());
        if !self.summary.is_empty() {
            out.push(format!("SUMMARY:{}", escape(&self.summary)));
        }
        if let Some(organizer) = &self.organizer_line {
            out.push(organizer.clone());
        }
        out.push(attendee);
        out.push("END:VEVENT".to_owned());
        out.push("END:VCALENDAR".to_owned());
        out.iter().map(|l| fold(l)).collect::<Vec<_>>().join("\r\n") + "\r\n"
    }
}

impl Invite {
    /// The meeting as an event for the user's own calendar (CalDAV): the
    /// invitation without its METHOD, with `status` as the answer of the
    /// attendee among `addresses`, and with the organizer marked
    /// `SCHEDULE-AGENT=CLIENT` (RFC 6638) so the server leaves telling the
    /// organizer to us. `None` for an invitation cached before its original
    /// text was kept.
    pub fn calendar_object(&self, addresses: &[String], status: PartStat) -> Option<String> {
        if self.source.is_empty() {
            return None;
        }
        let mine = |line: &Line| {
            address(line)
                .is_some_and(|a| addresses.iter().any(|m| m.eq_ignore_ascii_case(&a.email)))
        };
        let mut out = Vec::new();
        for line in unfold(&self.source) {
            out.push(match line.name.as_str() {
                "METHOD" => continue,
                "ATTENDEE" if mine(&line) => with_params(
                    &line.raw,
                    &[("PARTSTAT", Some(status.as_ical())), ("RSVP", None)],
                ),
                "ORGANIZER" => with_params(&line.raw, &[("SCHEDULE-AGENT", Some("CLIENT"))]),
                _ => line.raw,
            });
        }
        Some(out.iter().map(|l| fold(l)).collect::<Vec<_>>().join("\r\n") + "\r\n")
    }
}

/// Where the value of a content line starts: at the first colon outside
/// quotes.
fn value_start(raw: &str) -> Option<usize> {
    let mut quoted = false;
    raw.char_indices().find_map(|(i, c)| {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some(i),
            _ => {}
        }
        None
    })
}

/// `raw` with its parameters changed: each `(name, Some(value))` set (in
/// place, or added at the end), each `(name, None)` removed. The other
/// parameters stay as written.
fn with_params(raw: &str, changes: &[(&str, Option<&str>)]) -> String {
    let Some(colon) = value_start(raw) else {
        return raw.to_owned();
    };
    let (head, value) = (&raw[..colon], &raw[colon..]);
    // The parameters, split on semicolons outside quotes.
    let mut parts: Vec<String> = Vec::new();
    let mut quoted = false;
    let mut current = String::new();
    for c in head.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            ';' if !quoted => parts.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    parts.push(current);
    let mut left: Vec<(&str, Option<&str>)> = changes.to_vec();
    let mut out = parts.remove(0);
    for part in parts {
        let key = part.split('=').next().unwrap_or_default().trim();
        match left.iter().position(|(k, _)| k.eq_ignore_ascii_case(key)) {
            Some(i) => {
                if let (k, Some(v)) = left.remove(i) {
                    out.push_str(&format!(";{k}={v}"));
                }
            }
            None => {
                out.push(';');
                out.push_str(&part);
            }
        }
    }
    for (k, v) in left {
        if let Some(v) = v {
            out.push_str(&format!(";{k}={v}"));
        }
    }
    out + value
}

impl Invite {
    /// The starts of a recurring event's occurrences from `from` to `to`
    /// (its RRULE and RDATEs, less its EXDATEs), worked out here for
    /// servers that send the rule rather than the occurrences. Occurrences
    /// replaced by another event (RECURRENCE-ID) are for the caller to
    /// leave out. `None` for an event that does not recur, or a rule not
    /// understood.
    pub fn occurrences(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Option<Vec<When>> {
        if self.rrule.is_none() && self.rdates.is_empty() {
            return None;
        }
        let rule = match self.rrule.as_deref() {
            Some(rrule) => Some(crate::recurrence::Rule::parse(rrule)?),
            None => None,
        };
        let anchor = self.anchor.as_ref()?;
        let first = anchor.date();
        // A day either side: zones move occurrences across midnight.
        let last = (to + chrono::Duration::days(1)).date_naive();
        let until = rule
            .as_ref()
            .and_then(|r| r.until.as_deref())
            .and_then(|u| {
                let line = Line {
                    name: "UNTIL".into(),
                    params: Vec::new(),
                    value: u.to_owned(),
                    raw: String::new(),
                };
                time(&line, &[]).map(|w| instant(&w))
            });
        let past_until = |date: NaiveDate| until.is_some_and(|u| instant(&anchor.on(date)) > u);
        let excluded: Vec<DateTime<Utc>> = self.exdates.iter().map(instant).collect();
        let earliest = from - chrono::Duration::days(1);
        // Without a rule, the first occurrence is the only one besides
        // the RDATEs.
        let dates = match &rule {
            Some(rule) => rule.dates(first, last, past_until),
            None => vec![first],
        };
        let mut starts: Vec<When> = dates
            .into_iter()
            .filter(|d| *d >= earliest.date_naive())
            .map(|d| anchor.on(d))
            .collect();
        let latest = to + chrono::Duration::days(1);
        starts.extend(
            self.rdates
                .iter()
                .filter(|w| (earliest..=latest).contains(&instant(w)))
                .copied(),
        );
        starts.retain(|w| !excluded.contains(&instant(w)));
        starts.sort_by_key(instant);
        starts.dedup_by_key(|w| instant(w));
        Some(starts)
    }
}

/// An event's first occurrence as written: its date and time in its own
/// zone, to place the others.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Anchor {
    /// A whole day.
    Day(NaiveDate),
    /// A time in UTC.
    Utc(NaiveDateTime),
    /// A time in a zone the event describes.
    Zoned(NaiveDateTime, Box<Zone>),
    /// A time without a known zone: shown as written.
    Floating(NaiveDateTime),
}

impl Anchor {
    fn date(&self) -> NaiveDate {
        match self {
            Self::Day(d) => *d,
            Self::Utc(t) | Self::Zoned(t, _) | Self::Floating(t) => t.date(),
        }
    }

    /// The occurrence on `date`, at the first one's time of day.
    fn on(&self, date: NaiveDate) -> When {
        match self {
            Self::Day(_) => When::Day(date),
            Self::Utc(t) => When::At(Utc.from_utc_datetime(&date.and_time(t.time()))),
            Self::Zoned(t, zone) => {
                let local = date.and_time(t.time());
                zone.offset(local)
                    .and_then(|o| o.from_local_datetime(&local).single())
                    .map_or(When::Unzoned(local), |at| When::At(at.with_timezone(&Utc)))
            }
            Self::Floating(t) => When::Unzoned(date.and_time(t.time())),
        }
    }
}

fn anchor(line: &Line, zones: &[Zone]) -> Option<Anchor> {
    let value = line.value.trim();
    if line
        .param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || value.len() == 8
    {
        return NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()
            .map(Anchor::Day);
    }
    if let Some(utc) = value.strip_suffix('Z') {
        return NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S")
            .ok()
            .map(Anchor::Utc);
    }
    let t = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    Some(
        match line
            .param("TZID")
            .and_then(|id| zones.iter().find(|z| z.id == id))
        {
            Some(zone) => Anchor::Zoned(t, Box::new(zone.clone())),
            None => Anchor::Floating(t),
        },
    )
}

/// A moment to compare times by: whole days and times without a zone in
/// the computer's time zone.
pub fn instant(when: &When) -> DateTime<Utc> {
    let local = |naive: NaiveDateTime| {
        Local
            .from_local_datetime(&naive)
            .earliest()
            .map_or_else(|| naive.and_utc(), |t| t.with_timezone(&Utc))
    };
    match when {
        When::At(t) => *t,
        When::Unzoned(naive) => local(*naive),
        When::Day(day) => local(day.and_hms_opt(0, 0, 0).unwrap_or_default()),
    }
}

/// An iCalendar DURATION (`PT1H30M`, `P1D`, `P2W`); negative ones are
/// not event lengths and are refused, and so are lengths too long to count.
fn parse_duration(s: &str) -> Option<chrono::Duration> {
    let s = s.trim().strip_prefix('+').unwrap_or(s.trim());
    let rest = s.strip_prefix('P')?;
    let mut seconds = 0i64;
    let mut number = String::new();
    let mut in_time = false;
    for c in rest.chars() {
        match c {
            '0'..='9' => number.push(c),
            'T' => in_time = true,
            unit => {
                let n: i64 = number.parse().ok()?;
                number.clear();
                let unit = match (unit, in_time) {
                    ('W', false) => 7 * 86_400,
                    ('D', false) => 86_400,
                    ('H', true) => 3_600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
                seconds = seconds.checked_add(n.checked_mul(unit)?)?;
            }
        }
    }
    if !number.is_empty() {
        return None;
    }
    chrono::Duration::try_seconds(seconds)
}

/// One content line: name, parameters and value.
#[derive(Debug, Clone)]
struct Line {
    name: String,
    params: Vec<(String, String)>,
    value: String,
    raw: String,
}

impl Line {
    fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Joins folded lines and splits each into its parts.
fn unfold(ics: &str) -> Vec<Line> {
    let mut joined: Vec<String> = Vec::new();
    for raw in ics.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), joined.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ if raw.is_empty() => {}
            _ => joined.push(raw.to_owned()),
        }
    }
    joined
        .into_iter()
        .filter_map(|raw| split_line(&raw))
        .collect()
}

fn split_line(raw: &str) -> Option<Line> {
    let colon = value_start(raw)?;
    let (head, value) = (&raw[..colon], &raw[colon + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((
                k.trim().to_ascii_uppercase(),
                v.trim_matches('"').to_owned(),
            ))
        })
        .collect();
    Some(Line {
        name,
        params,
        value: value.to_owned(),
        raw: raw.to_owned(),
    })
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
}

/// Folds a line at 75 octets, on character boundaries.
fn fold(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + line.len() / 70 * 3);
    let mut width = 0;
    for c in line.chars() {
        let len = c.len_utf8();
        if width + len > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += len;
    }
    out
}

fn address(line: &Line) -> Option<Address> {
    let value = line.value.trim();
    let email = value
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("mailto:"))
        .map_or(value, |_| &value[7..]);
    (!email.is_empty()).then(|| Address {
        name: line
            .param("CN")
            .map(str::to_owned)
            .filter(|n| !n.is_empty()),
        email: email.to_owned(),
    })
}

/// A time zone from the invitation's VTIMEZONE: its standard offset and,
/// for zones with summer time, the summer offset and when each starts
/// (from the parts' yearly rules, such as the last Sunday of March).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Zone {
    id: String,
    standard: Option<ZonePart>,
    daylight: Option<ZonePart>,
}

/// The STANDARD or DAYLIGHT part of a zone: its offset, and when it
/// starts each year.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ZonePart {
    offset: i32,
    /// The first switch (DTSTART), in the local time before it.
    start: Option<NaiveDateTime>,
    /// How it repeats (`FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU`).
    rule: Option<crate::recurrence::Rule>,
}

impl ZonePart {
    /// When this part begins in `year`, local time.
    fn begins(&self, year: i32) -> Option<NaiveDateTime> {
        let start = self.start?;
        let day = match &self.rule {
            Some(rule) => rule.yearly_date(start.date(), year)?,
            None => start.date().with_year(year)?,
        };
        Some(day.and_time(start.time()))
    }
}

impl Zone {
    fn offset(&self, at: NaiveDateTime) -> Option<FixedOffset> {
        let seconds = match (&self.standard, &self.daylight) {
            (Some(std), Some(dst)) => {
                match (dst.begins(at.year()), std.begins(at.year())) {
                    (Some(summer), Some(winter)) => {
                        let in_summer = if summer < winter {
                            at >= summer && at < winter
                        } else {
                            // Southern hemisphere: summer spans the new year.
                            at >= summer || at < winter
                        };
                        if in_summer { dst.offset } else { std.offset }
                    }
                    _ => std.offset,
                }
            }
            (Some(part), None) | (None, Some(part)) => part.offset,
            (None, None) => return None,
        };
        FixedOffset::east_opt(seconds)
    }
}

/// Daylight or not, the offset, start and rule of a zone part being read.
type PartDraft = (
    bool,
    Option<i32>,
    Option<NaiveDateTime>,
    Option<crate::recurrence::Rule>,
);

fn zones(lines: &[Line]) -> Vec<Zone> {
    let mut zones = Vec::new();
    let mut current: Option<Zone> = None;
    // Daylight or not, and the part read so far.
    let mut part: Option<PartDraft> = None;
    for line in lines {
        match (line.name.as_str(), line.value.to_ascii_uppercase().as_str()) {
            ("BEGIN", "VTIMEZONE") => {
                current = Some(Zone {
                    id: String::new(),
                    standard: None,
                    daylight: None,
                })
            }
            ("END", "VTIMEZONE") => zones.extend(current.take()),
            ("TZID", _) => {
                if let Some(z) = &mut current {
                    z.id = line.value.clone();
                }
            }
            ("BEGIN", "STANDARD") => part = Some((false, None, None, None)),
            ("BEGIN", "DAYLIGHT") => part = Some((true, None, None, None)),
            ("TZOFFSETTO", _) => {
                if let Some(p) = &mut part {
                    p.1 = offset_seconds(&line.value);
                }
            }
            ("DTSTART", _) => {
                if let Some(p) = &mut part {
                    p.2 = NaiveDateTime::parse_from_str(line.value.trim(), "%Y%m%dT%H%M%S").ok();
                }
            }
            ("RRULE", _) => {
                if let Some(p) = &mut part {
                    p.3 = crate::recurrence::Rule::parse(&line.value);
                }
            }
            ("END", "STANDARD" | "DAYLIGHT") => {
                if let (Some(z), Some((daylight, Some(offset), start, rule))) =
                    (&mut current, part.take())
                {
                    let value = Some(ZonePart {
                        offset,
                        start,
                        rule,
                    });
                    if daylight {
                        z.daylight = value;
                    } else {
                        z.standard = value;
                    }
                }
            }
            _ => {}
        }
    }
    zones
}

/// The lines of the VTIMEZONE block for `id`.
fn zone_block(lines: &[Line], id: &str) -> Option<Vec<String>> {
    let mut block: Option<Vec<String>> = None;
    for line in lines {
        let upper = line.value.to_ascii_uppercase();
        if line.name == "BEGIN" && upper == "VTIMEZONE" {
            block = Some(vec![line.raw.clone()]);
            continue;
        }
        let Some(b) = &mut block else { continue };
        b.push(line.raw.clone());
        if line.name == "END" && upper == "VTIMEZONE" {
            let is_it = lines
                .iter()
                .any(|l| l.name == "TZID" && l.value == id && b.contains(&l.raw));
            if is_it {
                return block;
            }
            block = None;
        }
    }
    None
}

/// `+0530` or `-0800` (seconds east of UTC).
fn offset_seconds(s: &str) -> Option<i32> {
    let s = s.trim();
    let (sign, digits) = match s.chars().next()? {
        '+' => (1, &s[1..]),
        '-' => (-1, &s[1..]),
        _ => (1, s),
    };
    let hours: i32 = digits.get(..2)?.parse().ok()?;
    let minutes: i32 = digits.get(2..4)?.parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

fn time(line: &Line, zones: &[Zone]) -> Option<When> {
    let value = line.value.trim();
    if line
        .param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || value.len() == 8
    {
        return NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()
            .map(When::Day);
    }
    if let Some(utc) = value.strip_suffix('Z') {
        let t = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok()?;
        return Some(When::At(Utc.from_utc_datetime(&t)));
    }
    let t = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    let zoned = line
        .param("TZID")
        .and_then(|id| zones.iter().find(|z| z.id == id))
        .and_then(|z| z.offset(t))
        .and_then(|offset| offset.from_local_datetime(&t).single());
    Some(match zoned {
        Some(at) => When::At(at.with_timezone(&Utc)),
        None => When::Unzoned(t),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVITE: &str = "BEGIN:VCALENDAR\r
PRODID:-//Google Inc//Google Calendar 70.9054//EN\r
VERSION:2.0\r
METHOD:REQUEST\r
BEGIN:VTIMEZONE\r
TZID:Asia/Kolkata\r
BEGIN:STANDARD\r
TZOFFSETFROM:+0530\r
TZOFFSETTO:+0530\r
TZNAME:IST\r
DTSTART:19700101T000000\r
END:STANDARD\r
END:VTIMEZONE\r
BEGIN:VEVENT\r
DTSTART;TZID=Asia/Kolkata:20261202T100000\r
DTEND;TZID=Asia/Kolkata:20261202T110000\r
DTSTAMP:20261201T120000Z\r
ORGANIZER;CN=Ada Lovelace:mailto:ada@example.org\r
UID:abc123@google.com\r
ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;CN=Bob\r
  Builder;X-NUM-GUESTS=0:mailto:bob@example.org\r
SEQUENCE:2\r
SUMMARY:Design review\\, round 2\r
LOCATION:Room 4\r
BEGIN:VALARM\r
SUMMARY:Alarm\r
END:VALARM\r
END:VEVENT\r
END:VCALENDAR\r
";

    #[test]
    fn a_length_too_long_to_count_is_ignored() {
        let hours = |s| parse_duration(s).map(|d| d.num_hours());
        assert_eq!(hours("PT1H30M"), Some(1));
        assert_eq!(hours("P2W"), Some(336));
        assert_eq!(hours("P1DT2H"), Some(26));
        // Found by the fuzzer: these overflowed, or were out of range.
        assert_eq!(hours("P555555555555555555D"), None);
        assert_eq!(hours("PT9223372036854775807S"), None);
        assert_eq!(hours("PT9223372036854776S"), None);
        assert_eq!(hours("P9223372036854775807W"), None);
        // A length that can be counted, but ends past any date there is.
        let event = |start: &str, length: &str| {
            let ics = format!(
                "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:x\nDTSTART{start}\nDURATION:{length}\nBEGIN:VALARM\nTRIGGER:-{length}\nEND:VALARM\nEND:VEVENT\nEND:VCALENDAR\n"
            );
            Invite::parse(&ics).unwrap()
        };
        for start in [
            ":20261202T100000Z",
            ":20261202T100000",
            ";VALUE=DATE:20261202",
        ] {
            let long = event(start, "P15000000000000D");
            assert!(long.start.is_some() && long.end.is_none(), "{start}");
            assert!(event(start, "P2D").end.is_some(), "{start}");
        }
    }

    #[test]
    fn reads_an_invitation() {
        let i = Invite::parse(INVITE).unwrap();
        assert_eq!(i.method, Method::Request);
        assert_eq!(i.uid, "abc123@google.com");
        assert_eq!(i.sequence, 2);
        assert_eq!(i.summary, "Design review, round 2");
        assert_eq!(i.location.as_deref(), Some("Room 4"));
        assert_eq!(i.organizer.as_ref().unwrap().email, "ada@example.org");
        assert_eq!(
            i.organizer.as_ref().unwrap().name.as_deref(),
            Some("Ada Lovelace")
        );
        let bob = i.attendee(&["BOB@example.org".into()]).unwrap();
        assert_eq!(bob.address.name.as_deref(), Some("Bob Builder"));
        assert_eq!(bob.status, PartStat::NeedsAction);
        // 10:00 in India is 04:30 UTC.
        assert_eq!(
            i.start,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 12, 2, 4, 30, 0).unwrap()
            ))
        );
    }

    #[test]
    fn replies_with_the_answer() {
        let i = Invite::parse(INVITE).unwrap();
        let me = Address {
            name: Some("Bob Builder".into()),
            email: "bob@example.org".into(),
        };
        let reply = i.reply(&me, PartStat::Accepted);
        assert!(reply.contains("METHOD:REPLY\r\n"));
        assert!(reply.contains("UID:abc123@google.com\r\n"));
        assert!(reply.contains("SEQUENCE:2\r\n"));
        assert!(
            reply.contains("ATTENDEE;PARTSTAT=ACCEPTED;CN=\"Bob Builder\":mailto:bob@example.org")
        );
        assert!(reply.contains("DTSTART;TZID=Asia/Kolkata:20261202T100000\r\n"));
        assert!(reply.contains("BEGIN:VTIMEZONE\r\nTZID:Asia/Kolkata"));
        assert!(reply.lines().all(|l| l.len() <= 76), "lines are folded");
        // The reply reads back.
        let back = Invite::parse(&reply).unwrap();
        assert_eq!(back.method, Method::Reply);
        assert_eq!(back.attendees[0].status, PartStat::Accepted);
    }

    #[test]
    fn the_event_for_my_calendar() {
        let i = Invite::parse(INVITE).unwrap();
        let event = i
            .calendar_object(&["bob@example.org".into()], PartStat::Tentative)
            .unwrap();
        assert!(!event.contains("METHOD"), "{event}");
        let unfolded = event.replace("\r\n ", "");
        assert!(
            unfolded.contains(
                "ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=TENTATIVE;CN=Bob Builder;X-NUM-GUESTS=0:mailto:bob@example.org\r\n"
            ),
            "{event}"
        );
        assert!(
            unfolded.contains(
                "ORGANIZER;CN=Ada Lovelace;SCHEDULE-AGENT=CLIENT:mailto:ada@example.org\r\n"
            ),
            "{event}"
        );
        // Everything else is kept: the time zone, the alarm, the times.
        assert!(unfolded.contains("BEGIN:VTIMEZONE\r\nTZID:Asia/Kolkata"));
        assert!(unfolded.contains("BEGIN:VALARM"));
        let back = Invite::parse(&event).unwrap();
        assert_eq!(back.start, i.start);
        assert_eq!(back.attendees[0].status, PartStat::Tentative);
        assert_eq!(back.method, Method::Other);
    }

    #[test]
    fn dates_added_one_by_one_are_occurrences_too() {
        let at = |m, d, h| When::At(Utc.with_ymd_and_hms(2026, m, d, h, 0, 0).unwrap());
        let range = |e: &Invite| {
            e.occurrences(
                Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap(),
            )
            .unwrap()
        };
        // Only RDATEs, one of them a period, one left out again.
        let event = Invite::parse(
            "BEGIN:VEVENT\nUID:r\nDTSTART:20260105T090000Z\nDURATION:PT1H\n\
             RDATE:20260302T090000Z,20260601T090000Z\n\
             RDATE;VALUE=PERIOD:20260907T100000Z/PT1H\n\
             EXDATE:20260601T090000Z\nEND:VEVENT\n",
        )
        .unwrap();
        assert_eq!(range(&event), [at(1, 5, 9), at(3, 2, 9), at(9, 7, 10)]);
        // With a rule: the extra date joins the rule's, in order, once.
        let event = Invite::parse(
            "BEGIN:VEVENT\nUID:r\nDTSTART:20260105T090000Z\n\
             RRULE:FREQ=MONTHLY;COUNT=3\nRDATE:20260110T090000Z,20260205T090000Z\n\
             END:VEVENT\n",
        )
        .unwrap();
        assert_eq!(
            range(&event),
            [at(1, 5, 9), at(1, 10, 9), at(2, 5, 9), at(3, 5, 9)]
        );
        // A one-off event is not a repeating one.
        let once = Invite::parse("BEGIN:VEVENT\nUID:o\nDTSTART:20260105T090000Z\nEND:VEVENT\n");
        assert!(once.unwrap().occurrences(Utc::now(), Utc::now()).is_none());
    }

    #[test]
    fn a_weekly_meeting_keeps_its_time_across_summer_time() {
        let zone = "BEGIN:VTIMEZONE\nTZID:Berlin\nBEGIN:DAYLIGHT\nTZOFFSETTO:+0200\nDTSTART:19700329T020000\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\nEND:DAYLIGHT\nBEGIN:STANDARD\nTZOFFSETTO:+0100\nDTSTART:19701025T030000\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\nEND:STANDARD\nEND:VTIMEZONE\n";
        // Mondays at 09:00 Berlin time, an hour long.
        let event = Invite::parse(&format!(
            "{zone}BEGIN:VEVENT\nUID:w\nDTSTART;TZID=Berlin:20260216T090000\nDURATION:PT1H\nRRULE:FREQ=WEEKLY;UNTIL=20260420T235959Z\nEXDATE;TZID=Berlin:20260309T090000\nEND:VEVENT\n"
        ))
        .unwrap();
        assert_eq!(
            event.end,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 2, 16, 9, 0, 0).unwrap()
            )),
            "DURATION gives the end"
        );
        let at = |m, d, h| When::At(Utc.with_ymd_and_hms(2026, m, d, h, 0, 0).unwrap());
        let got = event
            .occurrences(
                Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap(),
            )
            .unwrap();
        // 08:00 UTC in winter, 07:00 UTC from the last Sunday of March
        // (the 29th); 9 March left out; none after UNTIL.
        assert_eq!(
            got,
            [
                at(3, 2, 8),
                at(3, 16, 8),
                at(3, 23, 8),
                at(3, 30, 7),
                at(4, 6, 7),
                at(4, 13, 7),
                at(4, 20, 7)
            ]
        );
        // An event that does not recur has no occurrences to work out.
        assert!(
            Invite::parse("BEGIN:VEVENT\nUID:x\nDTSTART:20260101T090000Z\nEND:VEVENT\n")
                .unwrap()
                .occurrences(Utc::now(), Utc::now())
                .is_none()
        );
    }

    #[test]
    fn every_event_of_a_calendar_object() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:r\r\nDTSTART:20261207T090000Z\r\n\
                   RECURRENCE-ID:20261207T090000Z\r\nSUMMARY:Standup\r\nEND:VEVENT\r\n\
                   BEGIN:VEVENT\r\nUID:r\r\nDTSTART:20261208T090000Z\r\nSTATUS:CANCELLED\r\n\
                   SUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let events = Invite::events(ics);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[1].start,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 12, 8, 9, 0, 0).unwrap()
            ))
        );
        assert!(!events[0].cancelled);
        assert!(events[1].cancelled);
        assert!(Invite::events("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n").is_empty());
    }

    #[test]
    fn parameters_are_changed_in_place() {
        assert_eq!(
            with_params(
                "ATTENDEE;RSVP=TRUE;CN=\"Doe; Jane: QA\";PARTSTAT=NEEDS-ACTION:mailto:j@x",
                &[("PARTSTAT", Some("ACCEPTED")), ("RSVP", None)]
            ),
            "ATTENDEE;CN=\"Doe; Jane: QA\";PARTSTAT=ACCEPTED:mailto:j@x"
        );
        assert_eq!(
            with_params(
                "ORGANIZER:mailto:a@x",
                &[("SCHEDULE-AGENT", Some("CLIENT"))]
            ),
            "ORGANIZER;SCHEDULE-AGENT=CLIENT:mailto:a@x"
        );
    }

    #[test]
    fn a_line_break_in_my_name_adds_no_line_to_the_reply() {
        let i = Invite::parse(INVITE).unwrap();
        let me = Address {
            name: Some("Bob\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:eve@evil.example".into()),
            email: "bob@example.org\r\nX-INJECTED:1".into(),
        };
        let reply = i.reply(&me, PartStat::Declined);
        let attendees: Vec<&str> = reply
            .split("\r\n")
            .filter(|l| l.starts_with("ATTENDEE"))
            .collect();
        assert_eq!(attendees.len(), 1, "{reply}");
        assert!(!reply.contains("\r\nX-INJECTED"), "{reply}");
        let back = Invite::parse(&reply).unwrap();
        assert_eq!(back.attendees.len(), 1);
        assert_eq!(back.attendees[0].status, PartStat::Declined);
    }

    #[test]
    fn utc_all_day_and_summer_time() {
        let utc = Invite::parse(
            "BEGIN:VEVENT\nUID:1\nDTSTART:20260101T090000Z\nDTEND;VALUE=DATE:20260102\nEND:VEVENT\n",
        )
        .unwrap();
        assert_eq!(
            utc.start,
            Some(When::At(Utc.with_ymd_and_hms(2026, 1, 1, 9, 0, 0).unwrap()))
        );
        assert_eq!(
            utc.end,
            Some(When::Day(NaiveDate::from_ymd_opt(2026, 1, 2).unwrap()))
        );
        let zone = "BEGIN:VTIMEZONE\nTZID:Berlin\nBEGIN:DAYLIGHT\nTZOFFSETTO:+0200\nDTSTART:19700329T020000\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\nEND:DAYLIGHT\nBEGIN:STANDARD\nTZOFFSETTO:+0100\nDTSTART:19701025T030000\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\nEND:STANDARD\nEND:VTIMEZONE\n";
        let summer = Invite::parse(&format!(
            "{zone}BEGIN:VEVENT\nUID:2\nDTSTART;TZID=Berlin:20260701T120000\nEND:VEVENT\n"
        ))
        .unwrap();
        assert_eq!(
            summer.start,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 7, 1, 10, 0, 0).unwrap()
            ))
        );
        let winter = Invite::parse(&format!(
            "{zone}BEGIN:VEVENT\nUID:3\nDTSTART;TZID=Berlin:20261201T120000\nEND:VEVENT\n"
        ))
        .unwrap();
        assert_eq!(
            winter.start,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 12, 1, 11, 0, 0).unwrap()
            ))
        );
        // An unknown zone keeps the time as written.
        let unknown =
            Invite::parse("BEGIN:VEVENT\nUID:4\nDTSTART;TZID=Mars:20261201T120000\nEND:VEVENT\n")
                .unwrap();
        assert!(matches!(unknown.start, Some(When::Unzoned(_))));
        assert!(Invite::parse("BEGIN:VCALENDAR\nEND:VCALENDAR\n").is_none());
    }
}
