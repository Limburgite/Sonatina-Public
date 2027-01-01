//! How much has been sung, day by day. Kept in the library folder; nothing
//! is estimated: a day's figures are the takes that were actually recorded.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Day {
    /// Seconds of recorded singing.
    pub secs: f64,
    pub takes: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    /// Keyed by local date, `YYYY-MM-DD`.
    pub days: BTreeMap<String, Day>,
}

/// Local date and time of day: (year, month, day, hour).
#[cfg(windows)]
pub fn local_now() -> (i32, u32, u32, u32) {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
    }
    let mut time = SystemTime::default();
    // SAFETY: GetLocalTime only writes the sixteen-byte structure it is given.
    unsafe { GetLocalTime(&mut time) };
    (time.year as i32, time.month as u32, time.day as u32, time.hour as u32)
}

/// Without a portable way to ask for the time zone, other systems use UTC.
#[cfg(not(windows))]
pub fn local_now() -> (i32, u32, u32, u32) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    (y, m, d, (secs.rem_euclid(86_400) / 3600) as u32)
}

/// Days since 1970-01-01 for a calendar date (Howard Hinnant's algorithm).
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = (if month <= 2 { year - 1 } else { year }) as i64;
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = (yoe + era * 400 + if month <= 2 { 1 } else { 0 }) as i32;
    (year, month, day)
}

fn key(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// 0 = Monday ... 6 = Sunday.
pub fn weekday(days: i64) -> usize {
    (days + 3).rem_euclid(7) as usize
}

impl Stats {
    fn path(library: &Path) -> PathBuf {
        library.join("stats.json")
    }

    pub fn load(library: &Path) -> Self {
        crate::env::read_kept(&Self::path(library))
    }

    pub fn save(&self, library: &Path) {
        crate::env::write_kept(&Self::path(library), self);
    }

    /// Count a finished take of `secs` seconds on `today` (days since 1970).
    pub fn add_take(&mut self, today: i64, secs: f64) {
        let day = self.days.entry(key(today)).or_default();
        day.secs += secs.max(0.0);
        day.takes += 1;
    }

    /// The seven days ending `today`, oldest first: (weekday, figures).
    pub fn week(&self, today: i64) -> Vec<(usize, Day)> {
        (today - 6..=today).map(|d| (weekday(d), self.days.get(&key(d)).copied().unwrap_or_default())).collect()
    }
}

pub fn today() -> i64 {
    let (y, m, d, _) = local_now();
    days_from_civil(y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip_and_weekdays_are_right() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(weekday(0), 3, "1 January 1970 was a Thursday");
        let day = days_from_civil(2026, 12, 6);
        assert_eq!(civil_from_days(day), (2026, 12, 6));
        assert_eq!(weekday(day), 6, "6 December 2026 is a Sunday");
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29) + 1), (2024, 3, 1));
        for d in [-800_000i64, -1, 0, 59, 11_016, 20_000, 60_000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        let (y, m, d, h) = local_now();
        assert!(y >= 2024 && (1..=12).contains(&m) && (1..=31).contains(&d) && h < 24);
    }

    #[test]
    fn takes_add_up_per_day_and_a_week_is_seven_days() {
        let today = days_from_civil(2026, 12, 6);
        let mut stats = Stats::default();
        stats.add_take(today, 200.0);
        stats.add_take(today, 100.0);
        stats.add_take(today - 2, 60.0);
        stats.add_take(today - 7, 999.0);
        let week = stats.week(today);
        assert_eq!(week.len(), 7);
        assert_eq!(week[6], (6, Day { secs: 300.0, takes: 2 }));
        assert_eq!(week[4], (4, Day { secs: 60.0, takes: 1 }));
        assert_eq!(week.iter().map(|(_, d)| d.takes).sum::<u32>(), 3, "last week's take is not in this week");
        let tmp = std::env::temp_dir().join(format!("sonatina-stats-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        stats.save(&tmp);
        assert_eq!(Stats::load(&tmp).days, stats.days);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
