use chrono::{Datelike, Duration, NaiveDateTime, Timelike};

/// A small, dependency-free 5-field cron evaluator (minute hour day-of-month month day-of-week).
/// Supports `*`, lists, ranges, and `/step`. Day-of-week accepts 0-7 (0 and 7 are Sunday).
pub fn next_run(expr: &str, after: NaiveDateTime) -> Result<NaiveDateTime, String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err("cron expression must have 5 fields: minute hour day month weekday".into());
    }
    let minutes = parse_field(fields[0], 0, 59)?;
    let hours = parse_field(fields[1], 0, 23)?;
    let doms = parse_field(fields[2], 1, 31)?;
    let months = parse_field(fields[3], 1, 12)?;
    let dows = parse_field(fields[4], 0, 7)?;
    let dom_any = fields[2].trim() == "*";
    let dow_any = fields[4].trim() == "*";

    // Start at the next whole minute strictly after `after`.
    let mut t = after
        .with_second(0)
        .and_then(|v| v.with_nanosecond(0))
        .unwrap_or(after)
        + Duration::minutes(1);
    let limit = t + Duration::days(366 * 5);
    while t <= limit {
        if !months.contains(&(t.month() as u32)) {
            let (y, m) = next_month(t.year(), t.month());
            t = NaiveDateTime::new(
                chrono::NaiveDate::from_ymd_opt(y, m, 1).ok_or("date overflow")?,
                chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
            );
            continue;
        }
        let dow = t.weekday().num_days_from_sunday();
        let dow_match = dows.contains(&dow) || (dow == 0 && dows.contains(&7));
        let dom_match = doms.contains(&(t.day() as u32));
        let day_match = match (dom_any, dow_any) {
            (true, true) => true,
            (true, false) => dow_match,
            (false, true) => dom_match,
            (false, false) => dom_match || dow_match,
        };
        if !day_match {
            t = (t + Duration::days(1))
                .date()
                .and_hms_opt(0, 0, 0)
                .ok_or("date overflow")?;
            continue;
        }
        if !hours.contains(&t.hour()) {
            // Advance to the next hour boundary (e.g. 10:03 -> 11:00).
            let next_hour = t + Duration::hours(1);
            t = next_hour
                .date()
                .and_hms_opt(next_hour.hour(), 0, 0)
                .unwrap_or(next_hour);
            continue;
        }
        if !minutes.contains(&t.minute()) {
            t += Duration::minutes(1);
            continue;
        }
        return Ok(t);
    }
    Err("cron expression has no occurrence in the next 5 years".into())
}

fn next_month(year: i32, month: u32) -> (i32, u32) {
    if month >= 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    }
}

fn parse_field(field: &str, min: u32, max: u32) -> Result<Vec<u32>, String> {
    let mut values = Vec::new();
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().map_err(|_| format!("invalid cron step: {part}"))?),
            None => (part, 1),
        };
        if step == 0 {
            return Err("cron step must be greater than zero".into());
        }
        let (start, end) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (
                a.parse::<u32>().map_err(|_| format!("invalid cron value: {part}"))?,
                b.parse::<u32>().map_err(|_| format!("invalid cron value: {part}"))?,
            )
        } else {
            let v = range.parse::<u32>().map_err(|_| format!("invalid cron value: {part}"))?;
            // A single value with a step means "from value to max".
            if part.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };
        if start < min || end > max || start > end {
            return Err(format!("cron field out of range ({min}-{max}): {part}"));
        }
        let mut v = start;
        while v <= end {
            values.push(v);
            v += step;
        }
    }
    values.sort_unstable();
    values.dedup();
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_five_minutes() {
        let after = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(10, 2, 30)
            .unwrap();
        let next = next_run("*/5 * * * *", after).unwrap();
        assert_eq!(next, chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(10, 5, 0).unwrap());
    }

    #[test]
    fn daily_at_time() {
        let after = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(10, 2, 0)
            .unwrap();
        let next = next_run("30 9 * * *", after).unwrap();
        assert_eq!(next, chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap().and_hms_opt(9, 30, 0).unwrap());
    }

    #[test]
    fn weekday_filter() {
        // 2026-01-01 is a Thursday. Next Monday is Jan 5.
        let after = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(10, 2, 0)
            .unwrap();
        let next = next_run("0 9 * * 1", after).unwrap();
        assert_eq!(next, chrono::NaiveDate::from_ymd_opt(2026, 1, 5).unwrap().and_hms_opt(9, 0, 0).unwrap());
    }

    #[test]
    fn rejects_bad_expression() {
        assert!(next_run("* * *", chrono::Local::now().naive_utc()).is_err());
        assert!(next_run("99 * * * *", chrono::Local::now().naive_utc()).is_err());
    }
}
