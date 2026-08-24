use chrono::{DateTime, Utc};

pub fn relative_time(from: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - from).num_seconds().max(0);
    let mins = secs / 60;
    let hours = mins / 60;
    let days = hours / 24;
    if mins < 2 {
        "just now".into()
    } else if hours < 1 {
        format!("{mins}m ago")
    } else if days < 1 {
        format!("{hours}h ago")
    } else {
        format!("{days}d ago")
    }
}

pub fn relative_time_str(iso: &str, now: DateTime<Utc>) -> String {
    match DateTime::parse_from_rfc3339(iso) {
        Ok(dt) => relative_time(dt.with_timezone(&Utc), now),
        Err(_) => String::new(),
    }
}

pub fn duration_str(secs: i64) -> String {
    if secs < 0 {
        return String::new();
    }
    let m = secs / 60;
    let s = secs % 60;
    let h = m / 60;
    let m = m % 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

pub fn duration_between(start: &str, end: &str) -> String {
    let Ok(s) = DateTime::parse_from_rfc3339(start) else { return String::new() };
    let Ok(e) = DateTime::parse_from_rfc3339(end) else { return String::new() };
    duration_str((e - s).num_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn relative_time_buckets() {
        let now = t(2026, 7, 30, 12, 0);
        assert_eq!(relative_time(t(2026, 7, 30, 11, 59), now), "just now");
        assert_eq!(relative_time(t(2026, 7, 30, 11, 30), now), "30m ago");
        assert_eq!(relative_time(t(2026, 7, 30, 9, 0), now), "3h ago");
        assert_eq!(relative_time(t(2026, 7, 28, 12, 0), now), "2d ago");
    }

    #[test]
    fn relative_time_str_bad_input_is_empty() {
        let now = t(2026, 7, 30, 12, 0);
        assert_eq!(relative_time_str("not-a-date", now), "");
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(duration_str(0), "0s");
        assert_eq!(duration_str(45), "45s");
        assert_eq!(duration_str(90), "1m 30s");
        assert_eq!(duration_str(3661), "1h 1m");
        assert_eq!(duration_str(-1), "");
    }

    #[test]
    fn duration_between_iso_strings() {
        assert_eq!(
            duration_between("2026-07-30T09:00:00Z", "2026-07-30T09:05:30Z"),
            "5m 30s"
        );
        assert_eq!(duration_between("bad", "2026-07-30T09:00:00Z"), "");
    }
}
