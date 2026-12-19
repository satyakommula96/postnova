// SPDX-License-Identifier: GPL-3.0-only

//! Recurring events (RFC 5545 RRULE), for calendars that send a meeting's
//! rule instead of its occurrences. Enough for what calendars really
//! produce: DAILY, WEEKLY, MONTHLY and YEARLY with INTERVAL, COUNT, UNTIL,
//! BYDAY (with ordinals such as `-1FR`), BYMONTHDAY, BYMONTH and BYSETPOS
//! (Outlook's "last weekday of the month"). Rules with rarer parts
//! (BYWEEKNO, BYYEARDAY, hourly rules) are not read at all: their dates
//! would come out wrong.
//!
//! Occurrences are dates in the event's own time zone; the time of day
//! stays that of the first one, so a 9:00 meeting stays at 9:00 across
//! summer time.

use chrono::{Datelike, Duration, Months, NaiveDate, Weekday};

/// How often a rule repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// A parsed RRULE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub freq: Freq,
    pub interval: u32,
    pub count: Option<u32>,
    /// The raw UNTIL value (a date, or a time in UTC or the event's zone).
    pub until: Option<String>,
    /// Weekdays, each with its ordinal in the month or year (`-1FR`).
    pub by_day: Vec<(Option<i32>, Weekday)>,
    pub by_month_day: Vec<i32>,
    pub by_month: Vec<u32>,
    /// Which of each period's dates count, from the start or (negative)
    /// the end: `BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1` is the last weekday.
    pub by_set_pos: Vec<i32>,
}

/// More occurrences than this are not worked out (a daily meeting for
/// thirty years is about eleven thousand).
const LIMIT: usize = 20_000;

fn weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

impl Rule {
    /// Reads `FREQ=WEEKLY;BYDAY=MO,WE;COUNT=10`. `None` for frequencies
    /// not handled (hourly and finer).
    pub fn parse(rrule: &str) -> Option<Self> {
        let mut rule = Rule {
            freq: Freq::Daily,
            interval: 1,
            count: None,
            until: None,
            by_day: Vec::new(),
            by_month_day: Vec::new(),
            by_month: Vec::new(),
            by_set_pos: Vec::new(),
        };
        let mut freq = None;
        for part in rrule.trim().split(';') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            let value = value.trim().to_ascii_uppercase();
            match key.trim().to_ascii_uppercase().as_str() {
                "FREQ" => {
                    freq = Some(match value.as_str() {
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        _ => return None,
                    });
                }
                "INTERVAL" => rule.interval = value.parse().ok().filter(|i| *i > 0)?,
                "COUNT" => rule.count = value.parse().ok(),
                "UNTIL" => rule.until = Some(value),
                "BYDAY" => {
                    for day in value.split(',') {
                        let day = day.trim();
                        let split = day.len().checked_sub(2)?;
                        // Not on a character's edge: not a weekday either.
                        let (ordinal, name) = day.split_at_checked(split)?;
                        let ordinal = match ordinal {
                            "" => None,
                            n => Some(n.trim_start_matches('+').parse().ok()?),
                        };
                        rule.by_day.push((ordinal, weekday(name)?));
                    }
                }
                "BYMONTHDAY" => {
                    rule.by_month_day = value
                        .split(',')
                        .filter_map(|d| d.trim().trim_start_matches('+').parse().ok())
                        .collect();
                }
                "BYMONTH" => {
                    rule.by_month = value
                        .split(',')
                        .filter_map(|m| m.trim().parse().ok())
                        .filter(|m| (1..=12).contains(m))
                        .collect();
                }
                "BYSETPOS" => {
                    rule.by_set_pos = value
                        .split(',')
                        .filter_map(|p| p.trim().trim_start_matches('+').parse().ok())
                        .filter(|p: &i32| *p != 0 && p.abs() <= 366)
                        .collect();
                }
                // Ignored, they would give wrong dates.
                "BYWEEKNO" | "BYYEARDAY" => return None,
                _ => {}
            }
        }
        rule.freq = freq?;
        Some(rule)
    }

    /// The dates the rule falls on, from `start` (the first occurrence)
    /// up to `last` included, in order. `past_until` tells whether a date
    /// is past UNTIL. COUNT counts from `start`, also before the dates
    /// wanted.
    pub fn dates(
        &self,
        start: NaiveDate,
        last: NaiveDate,
        past_until: impl Fn(NaiveDate) -> bool,
    ) -> Vec<NaiveDate> {
        let mut out = Vec::new();
        let mut counted = 0u32;
        let interval = self.interval.max(1);
        for period in 0..LIMIT {
            let Ok(period) = u32::try_from(period) else {
                break;
            };
            let Some(dates) = self.period(start, period * interval) else {
                break;
            };
            // The period starts after the last date wanted: done.
            if dates.first().is_some_and(|d| *d > last)
                || self.period_start(start, period * interval) > Some(last)
            {
                break;
            }
            for date in dates.into_iter().filter(|d| *d >= start) {
                if past_until(date) || self.count.is_some_and(|c| counted >= c) {
                    return out;
                }
                counted += 1;
                if date <= last {
                    out.push(date);
                }
            }
            if out.len() >= LIMIT {
                break;
            }
        }
        out
    }

    /// Where period `n` (already times INTERVAL) starts.
    fn period_start(&self, start: NaiveDate, n: u32) -> Option<NaiveDate> {
        match self.freq {
            Freq::Daily => start.checked_add_signed(Duration::days(n.into())),
            Freq::Weekly => {
                let monday = start - Duration::days(start.weekday().num_days_from_monday().into());
                monday.checked_add_signed(Duration::weeks(n.into()))
            }
            Freq::Monthly => start.with_day(1)?.checked_add_months(Months::new(n)),
            Freq::Yearly => NaiveDate::from_ymd_opt(start.year().checked_add(n as i32)?, 1, 1),
        }
    }

    /// The dates of period `n` (days, weeks, months or years after the
    /// first), sorted.
    fn period(&self, start: NaiveDate, n: u32) -> Option<Vec<NaiveDate>> {
        let from = self.period_start(start, n)?;
        let mut dates = match self.freq {
            Freq::Daily => {
                let fits =
                    self.by_day.is_empty() || self.by_day.iter().any(|(_, w)| *w == from.weekday());
                let month_fits = self.by_month.is_empty() || self.by_month.contains(&from.month());
                if fits && month_fits {
                    vec![from]
                } else {
                    Vec::new()
                }
            }
            Freq::Weekly => {
                let days: Vec<Weekday> = if self.by_day.is_empty() {
                    vec![start.weekday()]
                } else {
                    self.by_day.iter().map(|(_, w)| *w).collect()
                };
                days.into_iter()
                    .map(|w| from + Duration::days(w.num_days_from_monday().into()))
                    .filter(|d| self.by_month.is_empty() || self.by_month.contains(&d.month()))
                    .collect()
            }
            Freq::Monthly => {
                if self.by_month.is_empty() || self.by_month.contains(&from.month()) {
                    self.in_month(start, from.year(), from.month())
                } else {
                    Vec::new()
                }
            }
            Freq::Yearly => {
                let months = if self.by_month.is_empty() {
                    vec![start.month()]
                } else {
                    self.by_month.clone()
                };
                months
                    .into_iter()
                    .flat_map(|m| self.in_month(start, from.year(), m))
                    .collect()
            }
        };
        dates.sort();
        dates.dedup();
        if !self.by_set_pos.is_empty() {
            let picked = |p: &i32| {
                let i = if *p > 0 {
                    usize::try_from(*p - 1).ok()
                } else {
                    dates.len().checked_sub(p.unsigned_abs() as usize)
                };
                i.and_then(|i| dates.get(i).copied())
            };
            let mut kept: Vec<NaiveDate> = self.by_set_pos.iter().filter_map(picked).collect();
            kept.sort();
            kept.dedup();
            dates = kept;
        }
        Some(dates)
    }

    /// The day a yearly rule falls on in `year` (a time zone's switch:
    /// `BYMONTH=3;BYDAY=-1SU`), given its first date.
    pub fn yearly_date(&self, first: NaiveDate, year: i32) -> Option<NaiveDate> {
        let month = self.by_month.first().copied().unwrap_or(first.month());
        self.in_month(first, year, month).into_iter().next()
    }

    /// The days of one month the rule picks: BYDAY (all such weekdays, or
    /// the n-th), else BYMONTHDAY, else the first occurrence's day.
    fn in_month(&self, start: NaiveDate, year: i32, month: u32) -> Vec<NaiveDate> {
        let Some(first) = NaiveDate::from_ymd_opt(year, month, 1) else {
            return Vec::new();
        };
        let length = first
            .checked_add_months(Months::new(1))
            .map_or(31, |next| (next - first).num_days() as u32);
        let day = |d: i32| -> Option<NaiveDate> {
            let d = if d < 0 { length as i32 + d + 1 } else { d };
            u32::try_from(d)
                .ok()
                .filter(|d| (1..=length).contains(d))
                .and_then(|d| first.with_day(d))
        };
        if !self.by_day.is_empty() {
            let mut out = Vec::new();
            for (ordinal, weekday) in &self.by_day {
                let all: Vec<NaiveDate> = (1..=length)
                    .filter_map(|d| first.with_day(d))
                    .filter(|d| d.weekday() == *weekday)
                    .collect();
                match ordinal {
                    None => out.extend(all),
                    Some(n) if *n > 0 => out.extend(all.get(*n as usize - 1)),
                    Some(n) => out.extend(
                        all.len()
                            .checked_sub(n.unsigned_abs() as usize)
                            .and_then(|i| all.get(i)),
                    ),
                }
            }
            // BYMONTHDAY with BYDAY: both must hold.
            if !self.by_month_day.is_empty() {
                out.retain(|d| self.by_month_day.iter().any(|m| day(*m) == Some(*d)));
            }
            return out;
        }
        if !self.by_month_day.is_empty() {
            return self.by_month_day.iter().filter_map(|d| day(*d)).collect();
        }
        // A day this month lacks (the 31st) is skipped (RFC 5545 3.3.10).
        day(start.day() as i32).into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_with_any_text_is_read_without_panicking() {
        // Found by fuzzing: the weekday's two letters cut a character.
        assert!(Rule::parse("FREQ=WEEKLY;BYDAY=&9\0\u{4d3}\u{8}").is_none());
        assert!(Rule::parse("FREQ=WEEKLY;BYDAY=1ӓ").is_none());
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn dates(rule: &str, start: NaiveDate, last: NaiveDate) -> Vec<NaiveDate> {
        Rule::parse(rule).unwrap().dates(start, last, |_| false)
    }

    #[test]
    fn daily_with_count_and_interval() {
        assert_eq!(
            dates(
                "FREQ=DAILY;INTERVAL=2;COUNT=3",
                d(2026, 12, 30),
                d(2027, 2, 1)
            ),
            [d(2026, 12, 30), d(2027, 1, 1), d(2027, 1, 3)]
        );
    }

    #[test]
    fn weekly_on_several_days() {
        // Mondays and Wednesdays every other week, from a Wednesday.
        assert_eq!(
            dates(
                "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE",
                d(2026, 12, 2),
                d(2026, 12, 31)
            ),
            [
                d(2026, 12, 2),
                d(2026, 12, 14),
                d(2026, 12, 16),
                d(2026, 12, 28),
                d(2026, 12, 30)
            ]
        );
        // Without BYDAY: the first occurrence's weekday.
        assert_eq!(
            dates("FREQ=WEEKLY", d(2026, 12, 3), d(2026, 12, 20)),
            [d(2026, 12, 3), d(2026, 12, 10), d(2026, 12, 17)]
        );
    }

    #[test]
    fn monthly_by_position_and_day() {
        // The last Friday of each month.
        assert_eq!(
            dates("FREQ=MONTHLY;BYDAY=-1FR", d(2026, 11, 27), d(2027, 2, 28)),
            [
                d(2026, 11, 27),
                d(2026, 12, 25),
                d(2027, 1, 29),
                d(2027, 2, 26)
            ]
        );
        // The second Tuesday.
        assert_eq!(
            dates(
                "FREQ=MONTHLY;BYDAY=2TU;COUNT=2",
                d(2026, 12, 8),
                d(2027, 12, 31)
            ),
            [d(2026, 12, 8), d(2027, 1, 12)]
        );
        // The 31st is skipped in shorter months.
        assert_eq!(
            dates("FREQ=MONTHLY", d(2027, 1, 31), d(2027, 5, 31)),
            [d(2027, 1, 31), d(2027, 3, 31), d(2027, 5, 31)]
        );
        assert_eq!(
            dates("FREQ=MONTHLY;BYMONTHDAY=-1", d(2027, 1, 31), d(2027, 3, 31)),
            [d(2027, 1, 31), d(2027, 2, 28), d(2027, 3, 31)]
        );
    }

    #[test]
    fn yearly_and_until() {
        assert_eq!(
            dates("FREQ=YEARLY", d(2024, 2, 29), d(2029, 1, 1)),
            [d(2024, 2, 29), d(2028, 2, 29)],
            "only leap years have a 29 February"
        );
        let rule = Rule::parse("FREQ=DAILY;UNTIL=20261205T090000Z").unwrap();
        let got = rule.dates(d(2026, 12, 1), d(2026, 12, 31), |date| {
            date > d(2026, 12, 5)
        });
        assert_eq!(got.len(), 5);
        assert_eq!(rule.until.as_deref(), Some("20261205T090000Z"));
    }

    #[test]
    fn count_counts_from_the_first_occurrence() {
        // Ten daily occurrences from 1 December: only the 8th to the 10th
        // are left for a window starting on the 8th.
        let got = dates("FREQ=DAILY;COUNT=10", d(2026, 12, 1), d(2026, 12, 31));
        assert_eq!(got.last(), Some(&d(2026, 12, 10)));
        assert_eq!(got.len(), 10);
    }

    #[test]
    fn rules_not_handled() {
        assert!(Rule::parse("FREQ=HOURLY").is_none());
        assert!(Rule::parse("INTERVAL=2").is_none());
        assert!(Rule::parse("FREQ=WEEKLY;BYDAY=XX").is_none());
        // Parts that would give wrong dates if ignored.
        assert!(Rule::parse("FREQ=YEARLY;BYWEEKNO=20").is_none());
        assert!(Rule::parse("FREQ=YEARLY;BYYEARDAY=100").is_none());
    }

    #[test]
    fn set_position_picks_from_each_period() {
        // Outlook's "last weekday of the month".
        let last = "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1;COUNT=3";
        assert_eq!(
            dates(last, d(2026, 1, 30), d(2026, 12, 31)),
            [d(2026, 1, 30), d(2026, 2, 27), d(2026, 3, 31)]
        );
        // The first and second weekday.
        let first = "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=1,2";
        assert_eq!(
            dates(first, d(2026, 8, 3), d(2026, 9, 30)),
            [d(2026, 8, 3), d(2026, 8, 4), d(2026, 9, 1), d(2026, 9, 2)]
        );
        // A position the period lacks gives nothing that period.
        let fifth = "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=5";
        assert_eq!(
            dates(fifth, d(2026, 6, 29), d(2026, 9, 30)),
            [d(2026, 6, 29), d(2026, 8, 31)]
        );
    }
}
