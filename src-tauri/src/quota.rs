//! How much background work may cost. Onshape meters calls made with API keys
//! (a yearly limit per plan) but not those of a signed-in session, so the
//! change check and auto-save run slower and within a budget in API key mode.
//!
//! Every number of that policy is here: how often to check, whether to check
//! while the window is unfocused, and how much background work may use. Only
//! the stretching of the interval after quiet checks is in src/poll.ts.
//!
//! The counts are this computer's own. Onshape's count at
//! https://cad.onshape.com/user/developer is authoritative.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::auth::AuthMode;

/// How the UI paces the change check.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CheckPace {
    pub interval_secs: u64,
    /// Whether auto-save keeps checking while the window is unfocused.
    pub unfocused: bool,
}

const SIGNED_IN: CheckPace = CheckPace {
    interval_secs: 60,
    unfocused: true,
};
const METERED: CheckPace = CheckPace {
    interval_secs: 30 * 60,
    unfocused: false,
};

/// Calls a year on the Professional plan, per user.
pub const DEFAULT_LIMIT: u64 = 5_000;
/// The part of the yearly limit background work never touches.
const RESERVE_PERCENT: u64 = 20;
/// The yearly count is over this many days up to today. Onshape's own year
/// starts on a date the app does not know, so this can only count too much.
const YEAR_DAYS: u64 = 365;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn pace(mode: AuthMode) -> CheckPace {
    match mode {
        AuthMode::ApiKey => METERED,
        AuthMode::Password | AuthMode::Session => SIGNED_IN,
    }
}

/// The UTC date, "2026-12-24". Sorts like the time it stands for.
fn day(t: SystemTime) -> String {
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

    pub fn usage(&self, limit: u64, now: SystemTime) -> KeyUsage {
        let first = Self::first_day(now);
        KeyUsage {
            today: self.0.get(&day(now)).copied().unwrap_or(0),
            year: self.0.range(first..).map(|(_, n)| n).sum(),
            limit,
            day_budget: (limit / YEAR_DAYS).max(1),
        }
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
}

impl KeyUsage {
    /// Why background work has to leave the remaining calls alone, if so.
    pub fn background_block(&self, now: SystemTime) -> Option<String> {
        let reserve = self.limit * RESERVE_PERCENT / 100;
        if self.year >= self.limit - reserve {
            return Some(format!(
                "{} of {} API calls used in a year, the rest is kept for your exports",
                self.year, self.limit
            ));
        }
        if self.today >= self.day_budget {
            let into_day =
                now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) % DAY.as_secs();
            let hours = (DAY.as_secs() - into_day).div_ceil(3600);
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
    fn only_api_keys_slow_the_checks_down() {
        let signed_in = CheckPace {
            interval_secs: 60,
            unfocused: true,
        };
        assert_eq!(pace(AuthMode::Password), signed_in);
        assert_eq!(pace(AuthMode::Session), signed_in);
        let keys = pace(AuthMode::ApiKey);
        assert!(!keys.unfocused);
        assert_eq!(keys.interval_secs, 1800);
    }

    #[test]
    fn calls_are_counted_per_utc_day() {
        let mut l = CallLog::default();
        l.add(at("2026-12-24T23:59:59Z"));
        l.add(at("2026-12-25T00:00:00Z"));
        l.add(at("2026-12-25T12:00:00Z"));
        assert_eq!(l, log(&[("2026-12-24", 1), ("2026-12-25", 2)]));
        let u = l.usage(5000, at("2026-12-25T13:00:00Z"));
        assert_eq!((u.today, u.year, u.day_budget), (2, 3, 13));
        assert_eq!(l.usage(5000, at("2026-12-26T00:00:00Z")).today, 0);
    }

    #[test]
    fn days_older_than_a_year_are_dropped() {
        let mut l = log(&[("2025-12-24", 100), ("2025-12-25", 7)]);
        let now = at("2026-12-24T10:00:00Z");
        assert_eq!(l.usage(5000, now).year, 7);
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
        let used = |n| log(&[("2026-12-24", n)]).usage(5000, now);
        assert_eq!(used(12).background_block(now), None);
        let why = used(13).background_block(now).unwrap();
        assert!(why.starts_with("paused for 6 h"), "{why}");
    }

    #[test]
    fn background_work_never_takes_the_last_fifth_of_the_year() {
        let now = at("2026-12-24T00:00:00Z");
        let used = |n| log(&[("2026-06-01", n)]).usage(5000, now);
        assert_eq!(used(3999).background_block(now), None);
        let why = used(4000).background_block(now).unwrap();
        assert!(why.contains("4000 of 5000"), "{why}");
    }

    /// The point of it all: a year of background work, checking whenever it
    /// is allowed to, leaves the reserve untouched.
    #[test]
    fn a_year_of_checks_leaves_calls_for_exports() {
        let mut l = CallLog::default();
        let start = at("2026-01-01T00:00:00Z");
        let step = Duration::from_secs(pace(AuthMode::ApiKey).interval_secs);
        for i in 0..(365 * 48) {
            let now = start + step * i;
            if l.usage(DEFAULT_LIMIT, now).background_block(now).is_none() {
                l.add(now);
            }
        }
        let year = l.usage(DEFAULT_LIMIT, at("2026-12-31T23:59:59Z")).year;
        assert_eq!(year, 4000);
    }

    #[test]
    fn a_tiny_limit_still_works() {
        let now = at("2026-12-24T00:00:00Z");
        let u = CallLog::default().usage(1, now);
        assert_eq!(u.day_budget, 1);
        assert_eq!(u.background_block(now), None);
    }
}
