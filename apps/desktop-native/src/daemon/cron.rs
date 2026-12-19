//! Small five-field cron matcher for summary schedules.
//!
//! Fields are minute, hour, day-of-month, month and day-of-week (0-7, where
//! 0 and 7 are Sunday). Supported syntax: `*`, numbers, lists (`a,b`), ranges
//! (`a-b`), and steps (`*/n`, `a-b/n`, `a/n`). Matching uses the configured
//! fixed UTC offset so schedules do not depend on the host timezone database.

use anyhow::{Result, bail};
use chrono::{DateTime, Datelike, Timelike, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Field {
    bits: u64,
    wildcard: bool,
}

impl Field {
    fn matches(&self, value: u32) -> bool {
        value < 64 && (self.bits & (1u64 << value)) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    minute: Field,
    hour: Field,
    day_of_month: Field,
    month: Field,
    day_of_week: Field,
}

impl CronSchedule {
    pub fn parse(expr: &str) -> Result<Self> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            bail!("cron expression must have 5 fields (got {})", fields.len());
        }
        Ok(Self {
            minute: parse_field(fields[0], 0, 59, false)?,
            hour: parse_field(fields[1], 0, 23, false)?,
            day_of_month: parse_field(fields[2], 1, 31, false)?,
            month: parse_field(fields[3], 1, 12, false)?,
            day_of_week: parse_field(fields[4], 0, 7, true)?,
        })
    }

    /// Whether the schedule fires at the given UTC instant interpreted with
    /// `offset_minutes` east of UTC.
    pub fn matches(&self, at: DateTime<Utc>, offset_minutes: i32) -> bool {
        let local = at + chrono::Duration::minutes(i64::from(offset_minutes));
        self.matches_time(
            local.minute(),
            local.hour(),
            local.day(),
            local.month(),
            local.weekday().num_days_from_sunday(),
        )
    }

    fn matches_time(&self, minute: u32, hour: u32, day: u32, month: u32, dow: u32) -> bool {
        if !self.minute.matches(minute) || !self.hour.matches(hour) || !self.month.matches(month) {
            return false;
        }
        let date_ok = self.day_of_month.matches(day);
        let weekday_ok = self.day_of_week.matches(dow);
        // Standard cron: when both day fields are restricted, either matches.
        match (self.day_of_month.wildcard, self.day_of_week.wildcard) {
            (true, true) => true,
            (false, true) => date_ok,
            (true, false) => weekday_ok,
            (false, false) => date_ok || weekday_ok,
        }
    }
}

fn parse_field(raw: &str, min: u32, max: u32, sunday_alias: bool) -> Result<Field> {
    let mut bits = 0u64;
    let wildcard = raw.trim() == "*";
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            bail!("empty cron field item");
        }
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step
                    .parse()
                    .map_err(|_| anyhow::anyhow!("invalid cron step '{step}'"))?;
                if step == 0 {
                    bail!("cron step must be >= 1");
                }
                (range, step)
            }
            None => (part, 1),
        };
        let (start, end) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            let start = parse_value(a, min, max, sunday_alias)?;
            let end = parse_value(b, min, max, sunday_alias)?;
            if start > end {
                bail!("cron range start {start} is after end {end}");
            }
            (start, end)
        } else {
            let start = parse_value(range, min, max, sunday_alias)?;
            // `a/n` means every n starting at a through the field maximum.
            let end = if part.contains('/') { max } else { start };
            (start, end)
        };
        let mut value = start;
        while value <= end {
            set_bit(&mut bits, value, sunday_alias);
            value += step;
        }
    }
    if bits == 0 {
        bail!("cron field matches no values");
    }
    // Range 0-7 for Sunday: mirror 7 to 0.
    if sunday_alias && (bits & (1 << 7)) != 0 {
        bits |= 1;
    }
    Ok(Field { bits, wildcard })
}

fn parse_value(raw: &str, min: u32, max: u32, sunday_alias: bool) -> Result<u32> {
    let value: u32 = raw
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid cron value '{raw}'"))?;
    if value < min || value > max {
        bail!("cron value {value} is outside {min}-{max}");
    }
    if sunday_alias && value == 7 {
        return Ok(0);
    }
    Ok(value)
}

fn set_bit(bits: &mut u64, value: u32, sunday_alias: bool) {
    let value = if sunday_alias && value == 7 { 0 } else { value };
    *bits |= 1 << value;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0)
            .single()
            .expect("valid test instant")
    }

    #[test]
    fn wildcard_and_hourly_schedules_match() {
        let hourly = CronSchedule::parse("0 * * * *").unwrap();
        assert!(hourly.matches(at(2026, 1, 2, 3, 0), 0));
        assert!(!hourly.matches(at(2026, 1, 2, 3, 1), 0));
        let every_minute = CronSchedule::parse("* * * * *").unwrap();
        assert!(every_minute.matches(at(2026, 1, 2, 3, 17), 0));
    }

    #[test]
    fn daily_schedule_uses_configured_offset() {
        let daily = CronSchedule::parse("0 9 * * *").unwrap();
        // 09:00 at UTC+120 is 07:00 UTC.
        assert!(daily.matches(at(2026, 1, 2, 7, 0), 120));
        assert!(!daily.matches(at(2026, 1, 2, 9, 0), 120));
        // Crossing midnight with a negative offset.
        let midnight = CronSchedule::parse("0 0 * * *").unwrap();
        assert!(midnight.matches(at(2026, 1, 2, 5, 0), -300));
    }

    #[test]
    fn lists_ranges_steps_and_sunday_alias() {
        let schedule = CronSchedule::parse("5,10-12,20-29/5 * * * 7").unwrap();
        assert!(schedule.matches(at(2026, 1, 4, 1, 5), 0)); // Sunday
        assert!(schedule.matches(at(2026, 1, 4, 1, 11), 0));
        assert!(schedule.matches(at(2026, 1, 4, 1, 25), 0));
        assert!(!schedule.matches(at(2026, 1, 4, 1, 13), 0));
        assert!(!schedule.matches(at(2026, 1, 5, 1, 5), 0)); // Monday
    }

    #[test]
    fn weekly_cron_matches_sunday_midnight() {
        let weekly = CronSchedule::parse("0 0 * * 0").unwrap();
        assert!(weekly.matches(at(2026, 1, 4, 0, 0), 0));
        assert!(!weekly.matches(at(2026, 1, 5, 0, 0), 0));
    }

    #[test]
    fn day_fields_use_standard_or_semantics() {
        let schedule = CronSchedule::parse("0 0 15 * 1").unwrap();
        // 2026-01-15 is a Thursday; 2026-01-05 is a Monday.
        assert!(schedule.matches(at(2026, 1, 15, 0, 0), 0));
        assert!(schedule.matches(at(2026, 1, 5, 0, 0), 0));
        assert!(!schedule.matches(at(2026, 1, 6, 0, 0), 0));
    }

    #[test]
    fn invalid_expressions_are_rejected() {
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "10-5 * * * *",
            "x * * * *",
            "1,,2 * * * *",
        ] {
            assert!(CronSchedule::parse(bad).is_err(), "accepted {bad:?}");
        }
    }
}
