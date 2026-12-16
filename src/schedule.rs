use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone};

use crate::util;

#[derive(Debug, Clone)]
pub struct Schedule {
    pub start_at: Option<DateTime<Local>>,
    for_start: Option<DateTime<Local>>,
    pub wake: DateTime<Local>,
    pub run_minutes: u64,
    pub retry_minutes: u64,
}

pub fn wake_at(text: &str, now: DateTime<Local>) -> Result<DateTime<Local>> {
    next_at(text, now, "wake")
}

/// The next `HH:MM` after `now`. `what` names the time in errors, so a bad
/// `--at` says start time and a bad `--until` says wake time (#165).
fn next_at(text: &str, now: DateTime<Local>, what: &str) -> Result<DateTime<Local>> {
    let time = NaiveTime::parse_from_str(text.trim(), "%H:%M")
        .with_context(|| format!("{what} time {text:?} is not HH:MM"))?;
    let today = now.date_naive();
    let scheduled = Local.from_local_datetime(&today.and_time(time));
    if let Some(wake) = scheduled
        .earliest()
        .filter(|wake| *wake > now)
        .or_else(|| scheduled.latest().filter(|wake| *wake > now))
    {
        return Ok(wake);
    }
    if scheduled.earliest().is_none() && time > now.time() {
        bail!("that {what} time does not exist today");
    }
    let tomorrow = today
        .succ_opt()
        .with_context(|| format!("{what} date is out of range"))?;
    Local
        .from_local_datetime(&tomorrow.and_time(time))
        .earliest()
        .with_context(|| format!("that {what} time does not exist tomorrow"))
}

impl Schedule {
    pub fn resolve(
        at: Option<&str>,
        for_: Option<&str>,
        until: Option<&str>,
        run_minutes: u64,
        retry_minutes: u64,
        now: DateTime<Local>,
    ) -> Result<Self> {
        if run_minutes == 0 {
            bail!("--run-minutes must be at least 1");
        }
        let run_dur = i64::try_from(run_minutes)
            .ok()
            .and_then(Duration::try_minutes)
            .context("--run-minutes is too large")?;
        let start_at = at.map(|t| next_at(t, now, "start")).transpose()?;
        // `--at` with the minute it is now (14:20 at 14:20:30) means now, not this time tomorrow.
        let start_at = start_at.map(|s| {
            let today = s - Duration::days(1);
            if today <= now && now - today < Duration::minutes(1) {
                now
            } else {
                s
            }
        });
        let anchor = start_at.unwrap_or(now);
        anchor
            .checked_add_signed(run_dur)
            .context("--run-minutes is too large")?;
        let wake = match (for_, until) {
            (Some(d), _) => {
                let d = util::parse_duration(d)
                    .context("--for takes a duration like 6h, 90m or 1h30m")?;
                let d = Duration::from_std(d).context("--for duration is too large")?;
                anchor
                    .checked_add_signed(d)
                    .context("--for duration is too large")?
            }
            (None, Some(t)) => wake_at(t, anchor)?,
            (None, None) => wake_at("08:00", anchor)?,
        };
        let for_start = if start_at.is_none() && for_.is_some() {
            Some(anchor)
        } else {
            None
        };
        Ok(Self {
            start_at,
            for_start,
            wake,
            run_minutes,
            retry_minutes,
        })
    }

    pub fn remaining(&self, now: DateTime<Local>) -> Duration {
        (self.wake - now).max(Duration::zero())
    }

    pub fn run_deadline(&self, started: DateTime<Local>) -> (DateTime<Local>, bool) {
        let cap = i64::try_from(self.run_minutes)
            .ok()
            .and_then(Duration::try_minutes)
            .and_then(|d| started.checked_add_signed(d));
        match cap {
            Some(cap) if cap <= self.wake => (cap, false),
            _ => (self.wake, true),
        }
    }

    pub fn summary_line(
        &self,
        now: DateTime<Local>,
        max_tasks: usize,
        reserve_override: Option<f64>,
    ) -> String {
        let anchor = self.start_at.or(self.for_start).unwrap_or(now);
        // Count the span between the displayed start and wake minutes so the
        // times and span agree for both `--for` (#145) and `--until` started
        // past the half minute (#517).
        let span_minutes = self
            .wake
            .timestamp()
            .div_euclid(60)
            .saturating_sub(anchor.timestamp().div_euclid(60))
            .max(0);
        let span = format_span(Duration::minutes(span_minutes));
        let mut s = format!(
            "{} → {} ({span}) · {}m/run · max {}",
            anchor.format("%H:%M"),
            self.wake.format("%H:%M"),
            self.run_minutes,
            crate::report::count(max_tasks, "task", "tasks"),
        );
        if let Some(r) = reserve_override.filter(|r| *r > 0.0) {
            s.push_str(&format!(" · reserve {}%", util::set_percent(r)));
        }
        s
    }
}

pub fn format_span(dur: Duration) -> String {
    let total_secs = dur.num_seconds().max(0);
    let total_mins = total_secs / 60;
    if total_mins == 0 {
        return "<1m".into();
    }
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if hours >= 24 {
        format!("{}d {}h {mins}m", hours / 24, hours % 24)
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_day_keeps_the_requested_local_clock_time() {
        for (month, day) in [(3, 7), (10, 31)] {
            let now = Local
                .with_ymd_and_hms(2026, month, day, 23, 30, 0)
                .single()
                .unwrap();
            let wake = wake_at("07:30", now).unwrap();
            assert_eq!(wake.date_naive(), now.date_naive().succ_opt().unwrap());
            assert_eq!(wake.time(), NaiveTime::from_hms_opt(7, 30, 0).unwrap());
        }
    }

    #[test]
    fn start_at_anchors_for_and_until_times() {
        let now = Local.with_ymd_and_hms(2026, 12, 8, 22, 30, 0).unwrap();
        let s1 = Schedule::resolve(Some("01:00"), Some("6h"), None, 90, 45, now).unwrap();
        let expected_start = Local.with_ymd_and_hms(2026, 12, 9, 1, 0, 0).unwrap();
        assert_eq!(s1.start_at, Some(expected_start));
        assert_eq!(
            s1.wake,
            Local.with_ymd_and_hms(2026, 12, 9, 7, 0, 0).unwrap()
        );

        let s2 = Schedule::resolve(Some("01:00"), None, Some("08:00"), 90, 45, now).unwrap();
        assert_eq!(s2.start_at, Some(expected_start));
        assert_eq!(
            s2.wake,
            Local.with_ymd_and_hms(2026, 12, 9, 8, 0, 0).unwrap()
        );

        let s3 = Schedule::resolve(None, Some("1h30m"), None, 90, 45, now).unwrap();
        assert_eq!(
            s3.wake,
            Local.with_ymd_and_hms(2026, 12, 9, 0, 0, 0).unwrap()
        );
    }

    #[test]
    fn at_the_current_minute_starts_now() {
        let now = Local.with_ymd_and_hms(2026, 12, 8, 22, 30, 25).unwrap();
        let s = Schedule::resolve(Some("22:30"), Some("1h"), None, 90, 45, now).unwrap();
        assert_eq!(s.start_at, Some(now));
        assert_eq!(s.wake, now + Duration::hours(1));
        // A minute that has passed is still tomorrow's.
        let s = Schedule::resolve(Some("22:29"), Some("1h"), None, 90, 45, now).unwrap();
        assert_eq!(
            s.start_at,
            Some(Local.with_ymd_and_hms(2026, 12, 9, 22, 29, 0).unwrap())
        );
    }

    #[test]
    fn bad_at_names_the_start_time_and_bad_until_the_wake_time() {
        let now = Local.with_ymd_and_hms(2026, 12, 8, 22, 30, 0).unwrap();
        let err = Schedule::resolve(Some("7pm"), None, None, 90, 45, now).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("start time \"7pm\" is not HH:MM"),
            "{err}"
        );
        let err = Schedule::resolve(None, None, Some("7am"), 90, 45, now).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("wake time \"7am\" is not HH:MM"),
            "{err}"
        );
    }

    #[test]
    fn format_span_renders_hours_and_minutes() {
        assert_eq!(format_span(Duration::seconds(30)), "<1m");
        assert_eq!(format_span(Duration::minutes(45)), "45m");
        assert_eq!(format_span(Duration::minutes(135)), "2h 15m");
        assert_eq!(format_span(Duration::hours(9)), "9h 0m");
        assert_eq!(format_span(Duration::minutes(23 * 60 + 59)), "23h 59m");
        assert_eq!(format_span(Duration::hours(24)), "1d 0h 0m");
        assert_eq!(format_span(Duration::minutes(72 * 60 + 9)), "3d 0h 9m");
    }

    #[test]
    fn resolve_rejects_overflowing_run_minutes() {
        let now = Local.with_ymd_and_hms(2026, 12, 8, 22, 30, 0).unwrap();
        assert!(Schedule::resolve(None, None, Some("08:00"), 0, 45, now).is_err());
        assert!(
            Schedule::resolve(None, None, Some("08:00"), 153_722_867_280_913, 45, now).is_err()
        );
        assert!(Schedule::resolve(None, None, Some("08:00"), u64::MAX, 45, now).is_err());
    }

    #[test]
    fn run_deadline_detects_wake_cap() {
        let start = Local.with_ymd_and_hms(2026, 12, 9, 7, 35, 0).unwrap();
        let wake = Local.with_ymd_and_hms(2026, 12, 9, 8, 0, 0).unwrap();
        let sched = Schedule {
            start_at: None,
            for_start: None,
            wake,
            run_minutes: 90,
            retry_minutes: 45,
        };
        let (deadline, capped) = sched.run_deadline(start);
        assert_eq!(deadline, wake);
        assert!(capped);

        let early = Local.with_ymd_and_hms(2026, 12, 9, 1, 0, 0).unwrap();
        let (deadline2, capped2) = sched.run_deadline(early);
        assert_eq!(deadline2, early + Duration::minutes(90));
        assert!(!capped2);
    }

    #[test]
    fn summary_line_includes_window_and_reserve() {
        let now = Local.with_ymd_and_hms(2026, 12, 8, 23, 0, 0).unwrap();
        let sched = Schedule::resolve(None, None, Some("08:00"), 60, 45, now).unwrap();
        let line = sched.summary_line(now, 6, Some(20.0));
        assert!(line.contains("23:00 → 08:00 (9h 0m)"), "{line}");
        assert!(line.contains("60m/run"), "{line}");
        assert!(line.contains("reserve 20%"), "{line}");
        assert!(line.contains("max 6 tasks"), "{line}");
        // A reserve is shown as it was set, not rounded: 12.5 is not 12.
        let line = sched.summary_line(now, 6, Some(12.5));
        assert!(line.contains("reserve 12.5%"), "{line}");
        let line = sched.summary_line(now, 1, None);
        assert!(line.ends_with("max 1 task"), "{line}");
    }

    #[test]
    fn summary_line_rounds_the_span_to_the_nearest_minute() {
        let now = Local.with_ymd_and_hms(2026, 12, 8, 19, 51, 0).unwrap();
        let later = now + Duration::milliseconds(5);
        let sched = Schedule::resolve(None, Some("6h"), None, 90, 45, now).unwrap();
        let line = sched.summary_line(later, 6, None);
        assert!(line.contains("19:51 → 01:51 (6h 0m)"), "{line}");
        let sched = Schedule::resolve(None, Some("90m"), None, 90, 45, now).unwrap();
        let line = sched.summary_line(later, 6, None);
        assert!(line.contains("(1h 30m)"), "{line}");

        let half_past = Local.with_ymd_and_hms(2026, 12, 8, 17, 41, 35).unwrap();
        let sched = Schedule::resolve(None, None, Some("19:41"), 90, 45, half_past).unwrap();
        let line = sched.summary_line(half_past, 6, None);
        assert!(line.contains("17:41 → 19:41 (2h 0m)"), "{line}");
        let sched = Schedule::resolve(None, Some("2h"), None, 90, 45, half_past).unwrap();
        let line = sched.summary_line(half_past + Duration::milliseconds(5), 6, None);
        assert!(line.contains("17:41 → 19:41 (2h 0m)"), "{line}");

        let before_boundary =
            Local.with_ymd_and_hms(2026, 12, 8, 17, 41, 59).unwrap() + Duration::milliseconds(998);
        let sched = Schedule::resolve(None, Some("2h"), None, 90, 45, before_boundary).unwrap();
        let line = sched.summary_line(before_boundary + Duration::milliseconds(5), 6, None);
        assert!(line.contains("17:41 → 19:41 (2h 0m)"), "{line}");
        assert_eq!(sched.wake, before_boundary + Duration::hours(2));
    }
}
