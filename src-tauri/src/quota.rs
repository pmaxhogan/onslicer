//! How much background work may cost. Onshape meters calls made with API keys
//! (a yearly limit per plan) but not those of a signed-in session. With keys,
//! nothing looks for changes by itself (checks.rs), and auto-save, which can
//! still follow a check the user asked for, has a budget. Its numbers are here.
//!
//! The counts are this computer's own, so Onshape's word goes first: once it
//! answers a key call with 402, background work stops for the day whatever
//! the count says. Its count: https://cad.onshape.com/user/developer

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Calls a year per user on the Free and Standard plans (Professional: 5,000).
pub const DEFAULT_LIMIT: u64 = 2_500;
/// The part of the yearly limit background work never touches.
const RESERVE_PERCENT: u64 = 20;
/// The yearly count is over this many days up to today. Onshape's own year
/// starts on a date the app does not know, so this can only count too much.
const YEAR_DAYS: u64 = 365;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The UTC date, "2026-12-24". Sorts like the time it stands for.
pub fn day(t: SystemTime) -> String {
    let mut s = humantime::format_rfc3339_seconds(t).to_string();
    s.truncate(10);
    s
}

/// Calls made with API keys per UTC day, as stored in settings.json.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(transparent)]
pub struct CallLog(BTreeMap<String, u64>);

impl CallLog {
    /// Counts one call and drops the days that left the year.
    pub fn add(&mut self, now: SystemTime) {
        *self.0.entry(day(now)).or_default() += 1;
        let first = Self::first_day(now);
        self.0.retain(|d, _| *d >= first);
    }

    fn first_day(now: SystemTime) -> String {
        day(now - DAY * (YEAR_DAYS as u32 - 1))
    }

    /// `refused_on` is the day of Onshape's last 402 to a key call.
    pub fn usage(&self, limit: u64, refused_on: Option<&str>, now: SystemTime) -> KeyUsage {
        let first = Self::first_day(now);
        KeyUsage {
            today: self.0.get(&day(now)).copied().unwrap_or(0),
            year: self.0.range(first..).map(|(_, n)| n).sum(),
            limit,
            day_budget: (limit / YEAR_DAYS).max(1),
            refused: refused_on == Some(day(now).as_str()),
        }
    }
}

/// Every request to Onshape by the hour it was made in (UTC, "2026-12-24T17"),
/// so that the page can add up the user's own day: all, and those of checks for
/// changes.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(transparent)]
pub struct RequestLog(BTreeMap<String, [u64; 2]>);

impl RequestLog {
    pub fn add(&mut self, check: bool, now: SystemTime) {
        let hour = |t: SystemTime| {
            let mut s = humantime::format_rfc3339_seconds(t).to_string();
            s.truncate(13);
            s
        };
        let n = self.0.entry(hour(now)).or_default();
        n[0] += 1;
        n[1] += u64::from(check);
        let first = hour(now - DAY * 2);
        self.0.retain(|h, _| *h >= first);
    }
}

/// Calls made with API keys, for the settings dialog.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KeyUsage {
    pub today: u64,
    pub year: u64,
    pub limit: u64,
    /// Background work stops for the day once `today` reaches this. Exports
    /// count toward it but are never held back.
    pub day_budget: u64,
    /// Onshape said today that the limit is used up (402).
    pub refused: bool,
}

impl KeyUsage {
    /// Why background work has to leave the remaining calls alone, if so.
    pub fn background_block(&self, now: SystemTime) -> Option<String> {
        let into_day = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) % DAY.as_secs();
        let hours = (DAY.as_secs() - into_day).div_ceil(3600);
        if self.refused {
            return Some(format!(
                "Onshape says the yearly API call limit is used up (402), paused for {hours} h"
            ));
        }
        let reserve = self.limit * RESERVE_PERCENT / 100;
        if self.year >= self.limit - reserve {
            return Some(format!(
                "{} of {} API calls used in a year, the rest is kept for your exports",
                self.year, self.limit
            ));
        }
        if self.today >= self.day_budget {
            return Some(format!(
                "paused for {hours} h to save API calls for your exports ({} used today, \
                 background work stops at {})",
                self.today, self.day_budget
            ));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> SystemTime {
        humantime::parse_rfc3339(s).unwrap()
    }

    fn log(days: &[(&str, u64)]) -> CallLog {
        CallLog(days.iter().map(|(d, n)| (d.to_string(), *n)).collect())
    }

    #[test]
    fn calls_are_counted_per_utc_day() {
        let mut l = CallLog::default();
        l.add(at("2026-12-24T23:59:59Z"));
        l.add(at("2026-12-25T00:00:00Z"));
        l.add(at("2026-12-25T12:00:00Z"));
        assert_eq!(l, log(&[("2026-12-24", 1), ("2026-12-25", 2)]));
        let u = l.usage(5000, None, at("2026-12-25T13:00:00Z"));
        assert_eq!((u.today, u.year, u.day_budget), (2, 3, 13));
        assert_eq!(l.usage(5000, None, at("2026-12-26T00:00:00Z")).today, 0);
    }

    #[test]
    fn requests_are_counted_by_the_hour_for_two_days() {
        let mut l = RequestLog::default();
        l.add(true, at("2026-12-22T10:00:00Z"));
        l.add(true, at("2026-12-24T17:59:59Z"));
        l.add(false, at("2026-12-24T17:00:00Z"));
        l.add(false, at("2026-12-24T18:00:00Z"));
        let json = serde_json::to_value(&l).unwrap();
        let want = serde_json::json!({ "2026-12-24T17": [2, 1], "2026-12-24T18": [1, 0] });
        assert_eq!(json, want);
    }

    #[test]
    fn days_older_than_a_year_are_dropped() {
        let mut l = log(&[("2025-12-24", 100), ("2025-12-25", 7)]);
        let now = at("2026-12-24T10:00:00Z");
        assert_eq!(l.usage(5000, None, now).year, 7);
        l.add(now);
        assert_eq!(l, log(&[("2025-12-25", 7), ("2026-12-24", 1)]));
    }

    #[test]
    fn the_log_is_a_plain_map_on_disk() {
        let json = serde_json::to_value(log(&[("2026-12-24", 3)])).unwrap();
        assert_eq!(json, serde_json::json!({ "2026-12-24": 3 }));
    }

    #[test]
    fn background_work_stops_at_the_day_budget() {
        let now = at("2026-12-24T18:30:00Z");
        let used = |n| log(&[("2026-12-24", n)]).usage(5000, None, now);
        assert_eq!(used(12).background_block(now), None);
        let why = used(13).background_block(now).unwrap();
        assert!(why.starts_with("paused for 6 h"), "{why}");
    }

    #[test]
    fn background_work_never_takes_the_last_fifth_of_the_year() {
        let now = at("2026-12-24T00:00:00Z");
        let used = |n| log(&[("2026-06-01", n)]).usage(5000, None, now);
        assert_eq!(used(3999).background_block(now), None);
        let why = used(4000).background_block(now).unwrap();
        assert!(why.contains("4000 of 5000"), "{why}");
    }

    /// The point of it all: a year of background work, whenever it is allowed
    /// to, leaves the reserve untouched.
    #[test]
    fn a_year_of_auto_saves_leaves_calls_for_exports() {
        let mut l = CallLog::default();
        let start = at("2026-01-01T00:00:00Z");
        let step = Duration::from_secs(30 * 60);
        for i in 0..(365 * 48) {
            let now = start + step * i;
            if l.usage(DEFAULT_LIMIT, None, now)
                .background_block(now)
                .is_none()
            {
                l.add(now);
            }
        }
        let year = l
            .usage(DEFAULT_LIMIT, None, at("2026-12-31T23:59:59Z"))
            .year;
        assert_eq!(year, 2000);
    }

    #[test]
    fn a_402_stops_background_work_for_that_day_whatever_the_count_says() {
        let noon = at("2026-12-24T12:00:00Z");
        let empty = CallLog::default();
        let refused = empty.usage(5000, Some("2026-12-24"), noon);
        assert!(refused.refused);
        let why = refused.background_block(noon).unwrap();
        assert!(why.contains("402") && why.ends_with("12 h"), "{why}");
        let next = at("2026-12-25T00:00:00Z");
        let u = empty.usage(5000, Some("2026-12-24"), next);
        assert!(!u.refused);
        assert_eq!(u.background_block(next), None);
    }

    #[test]
    fn a_tiny_limit_still_works() {
        let now = at("2026-12-24T00:00:00Z");
        let u = CallLog::default().usage(1, None, now);
        assert_eq!(u.day_budget, 1);
        assert_eq!(u.background_block(now), None);
    }
}
