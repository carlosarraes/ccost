use anyhow::{Result, bail};
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Timeframe {
    Today,
    Yesterday,
    ThisWeek,
    ThisMonth,
    All,
    Range {
        since: Option<NaiveDate>,
        until: Option<NaiveDate>,
    },
    /// The `n` most recent days including today.
    Last(u32),
}

/// Inclusive local-date bounds as compact `YYYYMMDD` integers; `None` = unbounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DateRange {
    pub since: Option<u32>,
    pub until: Option<u32>,
}

impl DateRange {
    pub fn contains(&self, day: u32) -> bool {
        self.since.is_none_or(|s| day >= s) && self.until.is_none_or(|u| day <= u)
    }
}

pub fn compact(date: NaiveDate) -> u32 {
    date.year() as u32 * 10_000 + date.month() * 100 + date.day()
}

pub fn iso(day: u32) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        day / 10_000,
        day / 100 % 100,
        day % 100
    )
}

/// Calendar day of a timestamp in the system local timezone.
pub fn local_day(ts: DateTime<Utc>) -> u32 {
    compact(ts.with_timezone(&Local).date_naive())
}

pub fn resolve(tf: &Timeframe, today: NaiveDate) -> DateRange {
    let day = |d: NaiveDate| Some(compact(d));
    match tf {
        Timeframe::Today => DateRange {
            since: day(today),
            until: day(today),
        },
        Timeframe::Yesterday => {
            let y = today - chrono::Days::new(1);
            DateRange {
                since: day(y),
                until: day(y),
            }
        }
        Timeframe::ThisWeek => {
            let monday = today - chrono::Days::new(today.weekday().num_days_from_monday() as u64);
            DateRange {
                since: day(monday),
                until: day(today),
            }
        }
        Timeframe::ThisMonth => DateRange {
            since: day(today.with_day(1).expect("day 1 exists")),
            until: day(today),
        },
        Timeframe::All => DateRange::default(),
        Timeframe::Range { since, until } => DateRange {
            since: since.map(compact),
            until: until.map(compact),
        },
        Timeframe::Last(n) => DateRange {
            since: day(today - chrono::Days::new(n.saturating_sub(1) as u64)),
            until: day(today),
        },
    }
}

/// Strict `YYYY-MM-DD`; rejects impossible calendar dates.
pub fn parse_date(s: &str) -> Result<NaiveDate> {
    let bytes = s.as_bytes();
    let shape_ok = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 4 | 7) || b.is_ascii_digit());
    if !shape_ok {
        bail!("invalid date '{s}': expected YYYY-MM-DD");
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| anyhow::anyhow!("invalid date '{s}': not a real calendar date"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, dd: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, dd).unwrap()
    }

    #[test]
    fn resolves_named_timeframes() {
        let today = d(2026, 8, 26); // a Wednesday
        assert_eq!(
            resolve(&Timeframe::Today, today),
            DateRange {
                since: Some(20260826),
                until: Some(20260826)
            }
        );
        assert_eq!(resolve(&Timeframe::Yesterday, today).since, Some(20260825));
        assert_eq!(resolve(&Timeframe::ThisWeek, today).since, Some(20260824));
        assert_eq!(resolve(&Timeframe::ThisMonth, today).since, Some(20260801));
        assert_eq!(resolve(&Timeframe::Last(7), today).since, Some(20260820));
        assert_eq!(resolve(&Timeframe::All, today), DateRange::default());
    }

    #[test]
    fn range_is_inclusive() {
        let r = DateRange {
            since: Some(20260801),
            until: Some(20260831),
        };
        assert!(r.contains(20260801) && r.contains(20260831));
        assert!(!r.contains(20260731) && !r.contains(20260901));
    }

    #[test]
    fn parses_strict_dates() {
        assert_eq!(parse_date("2026-02-28").unwrap(), d(2026, 2, 28));
        for bad in [
            "2026-02-30",
            "2026-13-01",
            "2026/07/10",
            "2026-7-10",
            "20260710",
            "2026-07-10T00:00:00Z",
        ] {
            assert!(parse_date(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn iso_roundtrip() {
        assert_eq!(iso(compact(d(2026, 8, 5))), "2026-08-05");
    }
}
