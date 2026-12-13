//! Calendar files from invitations and servers, and their repeat rules:
//! read, answered and expanded over a year.
#![no_main]

use chrono::{NaiveDate, TimeZone, Utc};
use libfuzzer_sys::fuzz_target;
use mail_core::calendar::{Invite, PartStat};
use mail_core::models::Address;
use mail_core::recurrence::Rule;

fuzz_target!(|ics: &str| {
    let from = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let to = Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();
    let me = Address {
        name: None,
        email: "me@example.org".into(),
    };
    for event in Invite::events(ics).iter().take(4) {
        let _ = event.occurrences(from, to);
        let _ = event.reply(&me, PartStat::Accepted);
        let _ = event.calendar_object(std::slice::from_ref(&me.email), PartStat::Declined);
    }
    // The text as a rule on its own, too.
    if let Some(rule) = Rule::parse(ics) {
        let start = NaiveDate::from_ymd_opt(2026, 1, 31).unwrap();
        let last = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        let _ = rule.dates(start, last, |_| false);
        let _ = rule.yearly_date(start, 2028);
    }
});
