use std::sync::OnceLock;

use chrono::{DateTime, Datelike, Duration, Local, NaiveTime, TimeZone};
use regex::Regex;

pub const COMMON_PATTERNS: &[&str] = &[
    r"(?i)hit your (?:[\w-]+ ){0,3}limit",
    r"(?i)\b(?:usage|session|hour|weekly|go|plan) limit reached",
    r"(?im)rate[- ](?:limit (?:exceeded|reached)|limited(?:\s+(?:you|by)\b|[[:punct:]]|\s*$))",
    r"(?im)(?:^|error:?\s*)quota (?:exceeded|exhausted)",
    r"(?i)exceeded your current quota",
    r#"(?i)(?:"resource_exhausted"|resource_exhausted:)"#,
    r"(?i)(?:weekly|daily|monthly) limit (?:(?:was|has been) )?(?:reached|exceeded)",
];

const FAILURE_ONLY_PATTERNS: &[&str] = &[
    r"(?i)too many requests",
    r"(?i)\b(?:(?:error|status|code|http)(?:\s+code)?\W{0,3}|http/[\d.]+\s+)429\b",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    Ok,
    Failed,
}

pub struct Matcher {
    patterns: Vec<Regex>,
    failure_patterns: Vec<Regex>,
}

impl Matcher {
    pub fn new(extra: &[String]) -> Matcher {
        let mut patterns: Vec<Regex> = COMMON_PATTERNS
            .iter()
            .filter_map(|p| Regex::new(p).ok())
            .collect();
        for p in extra {
            if let Ok(re) = Regex::new(p) {
                patterns.push(re);
            }
        }
        let failure_patterns = FAILURE_ONLY_PATTERNS
            .iter()
            .filter_map(|p| Regex::new(p).ok())
            .collect();
        Matcher {
            patterns,
            failure_patterns,
        }
    }

    pub fn hit(&self, tail: &str, exit: ExitStatus, total_len: u64) -> bool {
        const WINDOW_BYTES: usize = 3000;
        const SUBJECT_CONTEXT_BYTES: usize = 32;
        static ACCOUNT_EXHAUSTION: OnceLock<Option<Regex>> = OnceLock::new();

        if exit == ExitStatus::Ok && total_len > 4096 {
            return false;
        }
        let window = last_chars(tail, WINDOW_BYTES);
        if self.patterns.iter().any(|re| re.is_match(window)) {
            return true;
        }
        if exit == ExitStatus::Failed && self.failure_patterns.iter().any(|re| re.is_match(window))
        {
            return true;
        }

        // The subject may cross the cutoff. The exhaustion phrase must start inside the window.
        let context = last_chars(tail, WINDOW_BYTES + SUBJECT_CONTEXT_BYTES);
        let window_start = context.len() - window.len();
        re(
            &ACCOUNT_EXHAUSTION,
            r"(?i)\b(?:you(?:['’]re| are(?: all)?|['’]ve run| have run| ran)|your (?:account|workspace) is) (out of (?:credits|tokens|usage))\b",
        )
        .is_some_and(|pattern| {
            pattern.captures_iter(context).any(|captures| {
                captures
                    .get(1)
                    .is_some_and(|phrase| phrase.start() >= window_start)
            })
        })
    }
}

fn last_chars(text: &str, n: usize) -> &str {
    if text.len() <= n {
        return text;
    }
    let mut start = text.len() - n;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn re(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

pub fn parse_reset(text: &str, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let text = last_chars(text, 3000);
    static EPOCH: OnceLock<Option<Regex>> = OnceLock::new();
    static UTC: OnceLock<Option<Regex>> = OnceLock::new();
    static IN: OnceLock<Option<Regex>> = OnceLock::new();
    static PART: OnceLock<Option<Regex>> = OnceLock::new();
    static CLOCK: OnceLock<Option<Regex>> = OnceLock::new();

    let epoch = re(&EPOCH, r#"(?:\||resets?_at"?\s*[:=]\s*)(\d{10})\b"#)?;
    if let Some(c) = epoch.captures_iter(text).last() {
        let secs: i64 = c[1].parse().ok()?;
        return Local.timestamp_opt(secs, 0).single();
    }

    // Codex after repeated 429s: `Try again at 2026-12-14 09:00:00 UTC.` Tools that print a
    // JavaScript date write it as `2026-12-14T09:00:00.000Z`, and some give the zone as an
    // offset, `+03:00` or `UTC+03:00`.
    let utc = re(
        &UTC,
        r"(?i)(?:(?:try again|retry) (?:at|after)|resets? at|available at)\s+(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?)\s*(?:(?:UTC)?([+-][0-9]{2}:?[0-9]{2})|UTC|Z)\b",
    )?;
    // Only a later, valid wait can supersede the last valid dated deadline.
    let mut reset = None;
    let mut remaining = text;
    for c in utc.captures_iter(text) {
        if let Some(deadline) = dated_deadline(&c) {
            reset = Some(deadline);
            remaining = &text[c.get(0)?.end()..];
        }
    }

    let within = re(
        &IN,
        r"(?i)(?:try again in|resets? in|refresh(?:es)? in|available in|retry in|retry after|try again after|wait|pausing [^.\n]{0,40}?\bfor)\s+((?:\d+(?:\.\d+)?\s*[a-z]+(?:[\s,]+(?:and\s+)?)?)+)",
    )?;
    for c in within.captures_iter(remaining) {
        // `[a-z]+` stops at a digit, so Go-style spans like `1h30m`, `6m0s`
        // and `1m12.5s` (OpenAI's 429s) split into their parts.
        let part = re(&PART, r"(?i)(\d+(?:\.\d+)?)\s*([a-z]+)")?;
        // Sum in microseconds so decimals like 0.1h don't pick up float noise,
        // then round the total up to whole seconds.
        let mut micros: i64 = 0;
        for p in part.captures_iter(&c[1]) {
            let n: f64 = p[1].parse().unwrap_or(0.0);
            let unit_secs = match p[2].to_ascii_lowercase().as_str() {
                "d" | "day" | "days" => 86_400.0,
                "h" | "hr" | "hrs" | "hour" | "hours" => 3_600.0,
                "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
                "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
                "ms" => 0.001,
                // `try again in 3 files`: not a span.
                _ => {
                    micros = 0;
                    break;
                }
            };
            micros = micros.saturating_add((n * unit_secs * 1e6).round() as i64);
        }
        if micros > 0 {
            let secs = (micros - 1) / 1_000_000 + 1;
            if let Some(at) = Duration::try_seconds(secs).and_then(|d| now.checked_add_signed(d)) {
                reset = Some(at);
            }
        }
    }
    if reset.is_some() {
        return reset;
    }

    let clock = re(
        &CLOCK,
        r"(?i)(?:resets?|reset at|try again at|available at|until)\s+(?:on\s+)?(?:at\s+)?(?:(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+(\d{1,2})(?:st|nd|rd|th)?(?:,?\s+(\d{4}))?,?\s+(?:at\s+)?)?(\d{1,2})(?::(\d{2}))?\s*([ap]\.?m\.?)?(?:\s*\(([^()\s]+)\)|\s+([a-z]+/[a-z0-9_+\-/]+)\b|\s+(utc|gmt|[ecmp][sd]?t)(?:([+-])(\d{1,2})(?::?(\d{2}))?)?\b)?",
    )?;
    clock
        .captures_iter(text)
        .filter_map(|c| parse_clock_capture(&c, now))
        .last()
}

fn parse_clock_capture(c: &regex::Captures<'_>, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let mut hour: u32 = c[4].parse().ok()?;
    let minute: u32 = c.get(5).map_or(Some(0), |m| m.as_str().parse().ok())?;
    match c.get(6).map(|m| m.as_str().to_ascii_lowercase()) {
        Some(ampm) if ampm.starts_with('p') && hour < 12 => hour += 12,
        Some(ampm) if ampm.starts_with('a') && hour == 12 => hour = 0,
        Some(_) => {}
        None if c.get(5).is_none() => return None,
        None => {}
    }
    let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
    // Claude Code names the zone it wrote the time in, like
    // `resets 3pm (America/New_York)`; that zone may not be this machine's.
    // A time without a zone, or with one that is not known, is local.
    // `UTC+03:00` or `GMT-5` is a fixed offset from UTC; an offset after
    // another abbreviation is not one this reads, so that time is local.
    if let Some(sign) = c.get(10) {
        let abbreviation = c[9].to_ascii_uppercase();
        let hours: i32 = c[11].parse().ok()?;
        let minutes: i32 = c.get(12).map_or(Some(0), |m| m.as_str().parse().ok())?;
        let seconds = (hours * 60 + minutes) * 60 * if sign.as_str() == "-" { -1 } else { 1 };
        return match chrono::FixedOffset::east_opt(seconds) {
            Some(offset) if minutes < 60 && (abbreviation == "UTC" || abbreviation == "GMT") => {
                clock_reset(&offset, c, time, now)
            }
            _ => clock_reset(&Local, c, time, now),
        };
    }
    let zone = c
        .get(7)
        .or(c.get(8))
        .or(c.get(9))
        .and_then(|z| named_zone(z.as_str()));
    match zone {
        Some(tz) => clock_reset(&tz, c, time, now),
        None => clock_reset(&Local, c, time, now),
    }
}

/// An IANA zone name, or one of the abbreviations limit messages use: `UTC`, `GMT`, and
/// the US zones `ET`/`EST`/`EDT`, `CT`, `MT` and `PT`, read with daylight saving as the
/// matching city keeps it.
fn named_zone(name: &str) -> Option<chrono_tz::Tz> {
    use chrono_tz::America::{Chicago, Denver, Los_Angeles, New_York};
    // The abbreviations come first: tzdata also has `EST` and `MST`, as fixed
    // offsets that keep no daylight saving.
    Some(match name.to_ascii_uppercase().as_str() {
        "UTC" | "GMT" | "Z" => chrono_tz::UTC,
        "ET" | "EST" | "EDT" => New_York,
        "CT" | "CST" | "CDT" => Chicago,
        "MT" | "MST" | "MDT" => Denver,
        "PT" | "PST" | "PDT" => Los_Angeles,
        _ => return name.parse::<chrono_tz::Tz>().ok(),
    })
}

fn dated_deadline(c: &regex::Captures) -> Option<DateTime<Local>> {
    let date = chrono::NaiveDate::parse_from_str(&c[1], "%Y-%m-%d").ok()?;
    let time = NaiveTime::parse_from_str(&c[2], "%H:%M:%S%.f")
        .or_else(|_| NaiveTime::parse_from_str(&c[2], "%H:%M"))
        .ok()?;
    let zone = match c.get(3) {
        Some(offset) => offset.as_str().parse::<chrono::FixedOffset>().ok()?,
        None => chrono::FixedOffset::east_opt(0)?,
    };
    zone.from_local_datetime(&date.and_time(time))
        .single()
        .map(|t| t.with_timezone(&Local))
}

/// The reset time a `CLOCK` match names, read as a time in `tz`.
fn clock_reset<Tz: TimeZone>(
    tz: &Tz,
    c: &regex::Captures,
    time: NaiveTime,
    now: DateTime<Local>,
) -> Option<DateTime<Local>> {
    let now = now.with_timezone(tz);
    if let (Some(mon), Some(day)) = (c.get(1), c.get(2)) {
        let month = month_number(mon.as_str())?;
        let day: u32 = day.as_str().parse().ok()?;
        // Codex writes the year (`Dec 14th, 2026 9:00 AM`); without one, a
        // date that has passed is next year's.
        let date = match c.get(3) {
            Some(year) => chrono::NaiveDate::from_ymd_opt(year.as_str().parse().ok()?, month, day)?,
            None => {
                let date = chrono::NaiveDate::from_ymd_opt(now.year(), month, day)?;
                if date < now.date_naive() - Duration::days(1) {
                    chrono::NaiveDate::from_ymd_opt(now.year() + 1, month, day)?
                } else {
                    date
                }
            }
        };
        return wall_clock(tz, date.and_time(time))
            .first()
            .map(|t| t.with_timezone(&Local));
    }
    // The first time this clock time comes round after now: later today, or on
    // a coming date in `tz`, so a daylight-saving change keeps the clock time.
    let today = now.date_naive();
    (0..3)
        .filter_map(|days| today.checked_add_days(chrono::Days::new(days)))
        .flat_map(|date| wall_clock(tz, date.and_time(time)))
        .find(|t| *t > now)
        .map(|t| t.with_timezone(&Local))
}

/// The instants a wall-clock time names in `tz`: both of them in the hour the
/// clocks repeat, and the time an hour on in the hour they skip.
fn wall_clock<Tz: TimeZone>(tz: &Tz, local: chrono::NaiveDateTime) -> Vec<DateTime<Tz>> {
    match tz.from_local_datetime(&local) {
        chrono::LocalResult::Single(t) => vec![t],
        chrono::LocalResult::Ambiguous(first, second) => vec![first, second],
        chrono::LocalResult::None => tz
            .from_local_datetime(&(local - Duration::hours(1)))
            .earliest()
            .map(|t| vec![t + Duration::hours(1)])
            .unwrap_or_default(),
    }
}

fn month_number(name: &str) -> Option<u32> {
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let key = name.to_ascii_lowercase();
    months
        .iter()
        .position(|m| key.starts_with(m))
        .map(|i| i as u32 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(h: u32, m: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 8, h, m, 0).unwrap()
    }

    #[test]
    fn a_429_is_a_limit_only_as_an_http_status() {
        let m = Matcher::new(&[]);
        for text in [
            "Error: 429 Too Many Requests",
            "error 429",
            "HTTP 429",
            "HTTP/1.1 429 Too Many Requests",
            "status: 429",
            "status code 429",
            r#"{"error": {"code": 429, "message": "slow down"}}"#,
        ] {
            assert!(m.hit(text, ExitStatus::Failed, 80), "{text}");
        }
        for text in [
            "Fixed #429: the upload form now checks the file size.",
            "Fix issue 429 in the upload form",
            "Reviewed PR 429 and left two comments.",
            "Opened pull request 429.",
            "Can now decode 429 files.",
            "Fixed barcode 429 in the scanner.",
        ] {
            assert!(!m.hit(text, ExitStatus::Ok, 80), "{text}");
            assert!(!m.hit(text, ExitStatus::Failed, 80), "{text}");
        }
        for reply in [
            "The login endpoint now returns status 429 after 5 failed tries. Tests pass.",
            "Clients that send too many requests now get a Retry-After header. Tests pass.",
        ] {
            assert!(!m.hit(reply, ExitStatus::Ok, reply.len() as u64), "{reply}");
        }
    }

    #[test]
    fn detects_limits_only_near_the_end_or_on_failure() {
        let m = Matcher::new(&[]);
        assert!(m.hit(
            "Claude AI usage limit reached|1796000000",
            ExitStatus::Failed,
            40
        ));
        assert!(m.hit(
            "You've hit your limit · resets 3am (Europe/Istanbul)",
            ExitStatus::Failed,
            60
        ));
        assert!(m.hit("Error: 429 Too Many Requests", ExitStatus::Failed, 30));
        assert!(m.hit("You've hit your monthly spend limit · your Fable limit resets Nov 25 at 9am (Europe/Istanbul). Switch to another model to continue.", ExitStatus::Failed, 120));
        assert!(!m.hit("all done", ExitStatus::Failed, 8));
        for reply in [
            "Added a usage limit to each API key. Tests pass.",
            "Show a banner when the team is out of credits. Tests pass.",
            "The workspace is out of credits.",
            "The editor no longer runs out of tokens on long files. Tests pass.",
            "You are out of tokenstore keys.",
            "The gRPC client now retries RESOURCE_EXHAUSTED with backoff. Tests pass.",
            "The sync now shows a friendly error when Drive says quota exceeded. Tests pass.",
            "The upload form now shows a Limit reached badge when the folder is full. Tests pass.",
            "Rate-limited the login endpoint to 5 tries a minute. Tests pass.",
        ] {
            assert!(!m.hit(reply, ExitStatus::Ok, reply.len() as u64), "{reply}");
        }
        assert!(m.hit(
            "[API Error: Quota exceeded for quota metric 'Generate Content API requests per minute']",
            ExitStatus::Failed,
            88,
        ));
        for (text, exit) in [
            ("You're out of credits.", ExitStatus::Failed),
            ("You’re out of credits.", ExitStatus::Failed),
            ("Your account is out of credits.", ExitStatus::Failed),
            ("Your workspace is out of credits.", ExitStatus::Failed),
            ("You are all out of credits.", ExitStatus::Failed),
            (
                "You have run out of usage for this month.",
                ExitStatus::Failed,
            ),
            ("You've run out of tokens.", ExitStatus::Ok),
            ("You’ve run out of tokens.", ExitStatus::Ok),
        ] {
            assert!(m.hit(text, exit, text.len() as u64), "{text}");
        }
        for reply in [
            "Added a daily limit to password reset emails. Tests pass.",
            "Lowered the monthly limit for free accounts to 50 exports. Tests pass.",
            "Users now see a banner when the daily limit is reached. Tests pass.",
        ] {
            assert!(!m.hit(reply, ExitStatus::Ok, reply.len() as u64), "{reply}");
        }
        for text in [
            "Your daily limit was reached.",
            "Your weekly limit has been exceeded.",
            "Monthly limit exceeded",
        ] {
            assert!(m.hit(text, ExitStatus::Failed, text.len() as u64), "{text}");
        }
        let long = format!(
            "{}\nadded a rate limiter, fixed usage limit docs",
            "x".repeat(5000)
        );
        assert!(!m.hit(&long, ExitStatus::Ok, long.len() as u64));
    }

    #[test]
    fn account_exhaustion_can_start_before_the_match_window() {
        let m = Matcher::new(&[]);
        let padding = "x".repeat(3000 - "out of credits.\n".len());
        for warning in [
            "You're out of credits.",
            "You’re out of credits.",
            "Your account is out of credits.",
            "Your workspace is out of credits.",
            "You are all out of credits.",
        ] {
            let reply = format!("{warning}\n{padding}");
            assert!(
                m.hit(&reply, ExitStatus::Failed, reply.len() as u64),
                "{warning}"
            );

            let older = format!("{reply}x");
            assert!(
                !m.hit(&older, ExitStatus::Failed, older.len() as u64),
                "{warning}"
            );
        }

        let reply = format!("The team is out of credits.\n{padding}");
        assert!(!m.hit(&reply, ExitStatus::Failed, reply.len() as u64));
    }

    #[test]
    fn custom_patterns() {
        let m = Matcher::new(&["out of juice".to_string()]);
        assert!(m.hit("agent: out of juice", ExitStatus::Failed, 20));
    }

    #[test]
    fn copilot_rate_limit_messages_are_limits() {
        let agent = crate::agents::all(&crate::config::Config::default())
            .into_iter()
            .find(|a| a.name == "copilot")
            .unwrap();
        let m = Matcher::new(&agent.limit_patterns);
        // from `copilot help limits` (Copilot CLI 1.0.124)
        for text in [
            "You've hit the rate limit for this model.",
            "You've hit your session rate limit.",
            "You've reached your weekly rate limit.",
            "You've hit your rate limit.",
            "Rate limited. Pausing 2 pending messages for 5 minutes before continuing.",
        ] {
            assert!(m.hit(text, ExitStatus::Failed, 80), "{text}");
        }
        assert!(!m.hit("Edited 3 files.", ExitStatus::Failed, 20));
    }

    #[test]
    fn claude_hour_limit_in_a_reply_is_not_a_limit() {
        let agents = crate::agents::all(&crate::config::Config::default());
        let claude = agents.iter().find(|a| a.name == "claude").unwrap();
        let m = Matcher::new(&claude.limit_patterns);
        assert!(m.hit(
            "5-hour limit reached ∙ resets 12:30am",
            ExitStatus::Failed,
            40
        ));
        assert!(m.hit(
            "Claude AI usage limit reached|1796000000",
            ExitStatus::Failed,
            40
        ));
        for text in [
            "Password reset links now expire after a 1-hour limit. Tests pass.",
            "Added the 24-hour limit to the session cache.",
            "Added a note about the Claude AI usage limit to the README. Tests pass.",
        ] {
            assert!(!m.hit(text, ExitStatus::Ok, 80), "{text}");
        }
    }

    #[test]
    fn opencode_qwen_and_aider_limit_messages_are_limits() {
        let agents = crate::agents::all(&crate::config::Config::default());
        let hits = |name: &str, text: &str| {
            let agent = agents.iter().find(|a| a.name == name).unwrap();
            Matcher::new(&agent.limit_patterns).hit(text, ExitStatus::Failed, 120)
        };
        // OpenCode 1.19.6, strings in its app code
        assert!(hits("opencode", "Free usage exceeded, subscribe to Go"));
        assert!(hits("opencode", "Go limit reached"));
        assert!(hits(
            "opencode",
            "Usage limit reached. It will reset in 3 hours."
        ));
        // Qwen Code 0.29.9
        assert!(hits(
            "qwen",
            "Quota exhausted: free allocated quota exceeded  Please retry after the reset time, or switch to another API key / auth method."
        ));
        assert!(hits("qwen", "Rate limit exceeded. Try again later."));
        // Aider 0.86.2 (aider/exceptions.py), and the wording OpenAI sends through it
        assert!(hits(
            "aider",
            "The API provider has rate limited you. Try again later or check your quotas."
        ));
        assert!(hits(
            "aider",
            "Insufficient credits with the API provider. Please add credits."
        ));
        assert!(hits(
            "aider",
            "You exceeded your current quota, please check your plan and billing details."
        ));
        assert!(!hits("aider", "Applied edit to src/main.rs"));
        // A reply that mentions the words mid-line is not a limit (#532)
        assert!(!hits(
            "aider",
            "The checkout now warns about insufficient credits before paying. Tests pass."
        ));
    }

    #[test]
    fn droid_amp_goose_and_crush_limit_messages_are_limits() {
        let agents = crate::agents::all(&crate::config::Config::default());
        let hits = |name: &str, text: &str| {
            let agent = agents.iter().find(|a| a.name == name).unwrap();
            Matcher::new(&agent.limit_patterns).hit(text, ExitStatus::Failed, 120)
        };
        // Factory Droid (docs.factory.com troubleshooting)
        assert!(hits("droid", "Standard Usage limit reached"));
        assert!(hits("droid", "Unrecoverable 402: usage limit reached"));
        // Goose (crates/oi-kit-provider-types/src/errors.rs)
        assert!(hits("goose", "Credits exhausted: add credits to continue"));
        // Amp
        assert!(hits("amp", "You have used up your usage balance"));
        assert!(!hits("goose", "Wrote 3 files"));
        // A reply that mentions the words mid-line is not a limit (#532)
        assert!(!hits(
            "goose",
            "The billing page now shows a Credits exhausted banner. Tests pass."
        ));
    }

    #[test]
    fn droid_runs_at_medium_autonomy() {
        let agents = crate::agents::all(&crate::config::Config::default());
        let droid = agents.iter().find(|a| a.name == "droid").unwrap();
        let at = droid.command.iter().position(|a| a == "--auto").unwrap();
        assert_eq!(droid.command[at + 1], "medium");
    }

    #[test]
    fn epoch_reset() {
        let t = parse_reset("Claude AI usage limit reached|1796000000", at(1, 0)).unwrap();
        assert_eq!(t.timestamp(), 1_796_000_000);
        let t = parse_reset(r#"{"resets_at":1794583192}"#, at(1, 0)).unwrap();
        assert_eq!(t.timestamp(), 1_794_583_192);
    }

    #[test]
    fn relative_reset() {
        let now = at(1, 0);
        let t = parse_reset("Try again in 2 hours 30 minutes.", now).unwrap();
        assert_eq!(t, now + Duration::minutes(150));
        let t = parse_reset("quota exceeded, retry in 45s", now).unwrap();
        assert_eq!(t, now + Duration::seconds(45));
        let t = parse_reset("Please retry in 15.002899939s.", now).unwrap();
        assert_eq!(t, now + Duration::seconds(16));
        let t = parse_reset("retry in 0.5s", now).unwrap();
        assert_eq!(t, now + Duration::seconds(1));
        let t = parse_reset("try again in 1.5m", now).unwrap();
        assert_eq!(t, now + Duration::seconds(90));
        let t = parse_reset("it will fully refresh in 4 hours, 58 minutes.", now).unwrap();
        assert_eq!(t, now + Duration::minutes(4 * 60 + 58));
        // Azure OpenAI
        let t = parse_reset("Please retry after 6 seconds.", now).unwrap();
        assert_eq!(t, now + Duration::seconds(6));
        let t = parse_reset("Rate limited. Try again after 2 minutes.", now).unwrap();
        assert_eq!(t, now + Duration::seconds(120));
        // Qwen: no span, no reset
        assert_eq!(parse_reset("Please retry after the reset time", now), None);
    }

    #[test]
    fn compact_spans() {
        let now = at(1, 0);
        for (text, secs) in [
            (
                "Rate limit reached for gpt-5 in organization org-x. Please try again in 6m0s.",
                360,
            ),
            ("Please try again in 1m12.5s.", 73),
            ("Please try again in 250ms.", 1),
            ("usage limit reached, try again in 1h30m", 5400),
            ("resets in 4h12m", 15_120),
        ] {
            assert_eq!(
                parse_reset(text, now),
                Some(now + Duration::seconds(secs)),
                "{text}"
            );
        }
        // A number and a word that is not a unit is not a span.
        assert_eq!(parse_reset("wait 5 more minutes", now), None);
    }

    #[test]
    fn clock_reset_rolls_to_tomorrow() {
        let t = parse_reset("You've hit your limit · resets 3am", at(1, 0)).unwrap();
        assert_eq!(t, at(3, 0));
        let t = parse_reset("5-hour limit reached ∙ resets 12:30am", at(23, 0)).unwrap();
        assert_eq!(t, at(0, 30) + Duration::days(1));
        let t = parse_reset("try again at 3:05 PM", at(1, 0)).unwrap();
        assert_eq!(t, at(15, 5));
    }

    #[test]
    fn copilot_pause_sets_the_wait() {
        // Copilot CLI's rate-limit line, as matched in `copilot_rate_limit_messages_are_limits`.
        let now = at(1, 0);
        let t = parse_reset(
            "Rate limited. Pausing 2 pending messages for 5 minutes before continuing.",
            now,
        );
        assert_eq!(t, Some(now + Duration::minutes(5)));
        let t = parse_reset(
            "Rate limited. Pausing 1 pending message for 30 seconds before continuing.",
            now,
        );
        assert_eq!(t, Some(now + Duration::seconds(30)));
        // "for" alone, without the pause, is not a wait.
        assert_eq!(parse_reset("Ran the tests for 5 minutes.", now), None);
    }

    #[test]
    fn dated_reset() {
        let t = parse_reset("weekly limit reached, resets Dec 11 at 9am", at(1, 0)).unwrap();
        assert_eq!(t, Local.with_ymd_and_hms(2026, 12, 11, 9, 0, 0).unwrap());
    }

    #[test]
    fn codex_utc_retry_deadline() {
        // codex-rs `terminal_error_event` after it gives up on 429s.
        let text = "exceeded retry limit, last status: 429 Too Many Requests. Try again at 2026-12-14 09:00:05 UTC.";
        let want = chrono::Utc
            .with_ymd_and_hms(2026, 12, 14, 9, 0, 5)
            .unwrap()
            .with_timezone(&Local);
        assert_eq!(parse_reset(text, at(1, 0)), Some(want));
        assert_eq!(
            parse_reset("Please retry after 2026-12-14T09:00:05Z.", at(1, 0)),
            Some(want)
        );
        assert_eq!(
            parse_reset("try again after 2026-12-14 09:00:05 UTC", at(1, 0)),
            Some(want)
        );
        // A JavaScript date, and a deadline with its offset.
        assert_eq!(
            parse_reset(
                "rate limited, try again at 2026-12-14T09:00:05.000Z",
                at(1, 0)
            ),
            Some(want)
        );
        assert_eq!(
            parse_reset(
                "quota exhausted, resets at 2026-12-14T12:00:05+03:00.",
                at(1, 0)
            ),
            Some(want)
        );
        assert_eq!(
            parse_reset("retry at 2026-12-14 04:00:05 -0500", at(1, 0)),
            Some(want)
        );
        for text in [
            "retry after 2026-12-14 12:00:05 UTC+03:00",
            "try again after 2026-12-14 04:00:05 UTC-05:00",
            "retry after 6 seconds\ntry again after 2026-12-14T09:00:05Z",
            "retry at 2026-12-14T09:00:05Z\nretry after 2026-02-30T09:00:05Z",
            "retry at 2026-12-14T09:00:05Z\nretry after 2026-12-14T25:00:05Z",
        ] {
            assert_eq!(parse_reset(text, at(1, 0)), Some(want), "{text}");
        }
        let now = at(1, 0);
        assert_eq!(
            parse_reset(
                "retry after 2026-12-14T09:00:05Z\nretry after 6 seconds",
                now
            ),
            Some(now + Duration::seconds(6))
        );
        // Without UTC there is no telling the zone: no guess.
        assert_eq!(
            parse_reset("try again at 2026-12-14 09:00:05", at(1, 0)),
            None
        );
    }

    #[test]
    fn codex_dated_reset() {
        // codex-rs `format_retry_timestamp`: `%b %-d{suffix}, %Y %-I:%M %p`
        // when the reset is not today.
        let now = Local.with_ymd_and_hms(2026, 12, 13, 22, 0, 0).unwrap();
        for (text, want) in [
            (
                "You've hit your usage limit. Upgrade to Pro or try again at Dec 14th, 2026 9:00 AM.",
                Local.with_ymd_and_hms(2026, 12, 14, 9, 0, 0).unwrap(),
            ),
            (
                "try again at Jan 1st, 2027 12:05 AM.",
                Local.with_ymd_and_hms(2027, 1, 1, 0, 5, 0).unwrap(),
            ),
            (
                "try again at Dec 22nd, 2026 3:41 PM.",
                Local.with_ymd_and_hms(2026, 12, 22, 15, 41, 0).unwrap(),
            ),
            (
                "resets Dec 23rd, 2026 at 9am",
                Local.with_ymd_and_hms(2026, 12, 23, 9, 0, 0).unwrap(),
            ),
        ] {
            assert_eq!(parse_reset(text, now), Some(want), "{text}");
        }
    }

    #[test]
    fn claude_spend_limit_text() {
        let text = "You've hit your monthly spend limit · your Fable limit resets Nov 25 at 9am (Europe/Istanbul). Switch to another model to continue.";
        let t = parse_reset(
            text,
            Local.with_ymd_and_hms(2026, 11, 21, 18, 2, 0).unwrap(),
        )
        .unwrap();
        assert_eq!(t, zoned(chrono_tz::Europe::Istanbul, 2026, 11, 25, 9, 0));
    }

    fn zoned(tz: chrono_tz::Tz, y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Local> {
        tz.with_ymd_and_hms(y, mo, d, h, mi, 0)
            .unwrap()
            .with_timezone(&Local)
    }

    #[test]
    fn clock_reset_is_read_in_the_zone_it_names() {
        use chrono_tz::{America::New_York, Asia::Tokyo, Europe::Istanbul};
        // 13:00 UTC on Dec 8: 08:00 in New York, 16:00 in Istanbul,
        // 22:00 in Tokyo, whatever zone the machine is in.
        let now = zoned(chrono_tz::UTC, 2026, 12, 8, 13, 0);
        for (text, want) in [
            (
                "You've hit your limit · resets 3pm (America/New_York)",
                zoned(New_York, 2026, 12, 8, 15, 0),
            ),
            // 3am has passed in Istanbul, so it is tomorrow's.
            (
                "You've hit your limit · resets 3am (Europe/Istanbul)",
                zoned(Istanbul, 2026, 12, 9, 3, 0),
            ),
            (
                "Claude usage limit reached. Your limit will reset at 11pm (Asia/Tokyo).",
                zoned(Tokyo, 2026, 12, 8, 23, 0),
            ),
            (
                "5-hour limit reached ∙ resets 12:30am America/New_York",
                zoned(New_York, 2026, 12, 9, 0, 30),
            ),
            (
                "Weekly limit reached ∙ resets Dec 15, 9am (Europe/Istanbul)",
                zoned(Istanbul, 2026, 12, 15, 9, 0),
            ),
            (
                "resets Dec 15 at 9am (Europe/Istanbul)",
                zoned(Istanbul, 2026, 12, 15, 9, 0),
            ),
            (
                "resets 3pm (UTC)",
                zoned(chrono_tz::UTC, 2026, 12, 8, 15, 0),
            ),
            (
                "Usage limit reached. Resets at 3:00 PM UTC.",
                zoned(chrono_tz::UTC, 2026, 12, 8, 15, 0),
            ),
            (
                "limit resets at 9am PT",
                zoned(chrono_tz::America::Los_Angeles, 2026, 12, 8, 9, 0),
            ),
            ("try again at 5pm EST", zoned(New_York, 2026, 12, 8, 17, 0)),
            (
                "resets 4pm (PT)",
                zoned(chrono_tz::America::Los_Angeles, 2026, 12, 8, 16, 0),
            ),
            (
                "resets Jan 2, 2027 at 9am CT",
                zoned(chrono_tz::America::Chicago, 2027, 1, 2, 9, 0),
            ),
            ("resets 7pm GMT", zoned(chrono_tz::UTC, 2026, 12, 8, 19, 0)),
        ] {
            assert_eq!(parse_reset(text, now), Some(want), "{text}");
        }
    }

    #[test]
    fn us_abbreviations_keep_daylight_saving_in_summer() {
        // 12:00 UTC on Jul 1: New York is UTC-4 and Denver UTC-6, not the
        // fixed -5 and -7 of tzdata's `EST` and `MST`.
        let now = zoned(chrono_tz::UTC, 2026, 7, 1, 12, 0);
        for (text, want) in [
            (
                "try again at 5pm EST",
                zoned(chrono_tz::UTC, 2026, 7, 1, 21, 0),
            ),
            ("resets 5pm (EST)", zoned(chrono_tz::UTC, 2026, 7, 1, 21, 0)),
            ("resets 5pm MST", zoned(chrono_tz::UTC, 2026, 7, 1, 23, 0)),
            (
                "resets Jul 15, 2027 at 5pm EST",
                zoned(chrono_tz::UTC, 2027, 7, 15, 21, 0),
            ),
            (
                "resets 5pm (America/New_York)",
                zoned(chrono_tz::UTC, 2026, 7, 1, 21, 0),
            ),
        ] {
            assert_eq!(parse_reset(text, now), Some(want), "{text}");
        }
    }

    #[test]
    fn a_utc_offset_is_read_with_its_offset() {
        let now = zoned(chrono_tz::UTC, 2026, 12, 8, 5, 0);
        for (text, want) in [
            (
                "resets at 9am UTC+03:00",
                zoned(chrono_tz::UTC, 2026, 12, 8, 6, 0),
            ),
            (
                "resets 3pm GMT-5",
                zoned(chrono_tz::UTC, 2026, 12, 8, 20, 0),
            ),
            (
                "resets at 9am UTC",
                zoned(chrono_tz::UTC, 2026, 12, 8, 9, 0),
            ),
        ] {
            assert_eq!(parse_reset(text, now), Some(want), "{text}");
        }
        // Minutes past 59 are not an offset, so the time is local.
        assert_eq!(
            parse_reset("resets at 9am UTC+00:99", now),
            parse_reset("resets at 9am", now)
        );
    }

    #[test]
    fn a_clock_reset_keeps_its_clock_time_across_a_daylight_saving_change() {
        use chrono_tz::America::{Los_Angeles, New_York};
        let utc = |mo, d, h, mi| zoned(chrono_tz::UTC, 2026, mo, d, h, mi);
        for (text, now, want) in [
            // Today's 9am has passed; tomorrow's comes after the clocks go forward.
            (
                "resets 9am ET",
                utc(3, 7, 16, 0),
                zoned(New_York, 2026, 3, 8, 9, 0),
            ),
            (
                "resets 9am PT",
                utc(3, 8, 2, 0),
                zoned(Los_Angeles, 2026, 3, 8, 9, 0),
            ),
            // 2:30am is skipped on Mar 8 in New York; it is read an hour on.
            ("resets 2:30am ET", utc(3, 8, 5, 0), utc(3, 8, 7, 30)),
            // 1:30am comes twice on Nov 1 in Los Angeles; the second is still ahead.
            ("resets 1:30am PT", utc(11, 1, 8, 45), utc(11, 1, 9, 30)),
        ] {
            assert_eq!(parse_reset(text, now), Some(want), "{text}");
        }
    }

    #[test]
    fn clock_reset_without_a_known_zone_is_local() {
        let now = at(13, 0);
        assert_eq!(parse_reset("resets 3pm", now), Some(at(15, 0)));
        assert_eq!(
            parse_reset("resets 3pm (Mars/Olympus)", now),
            Some(at(15, 0))
        );
        assert_eq!(parse_reset("resets 3pm (local time)", now), Some(at(15, 0)));
        // Abbreviations that name more than one zone are not guessed.
        assert_eq!(parse_reset("resets 3pm IST", now), Some(at(15, 0)));
        assert_eq!(parse_reset("resets 3pm etc", now), Some(at(15, 0)));
        assert_eq!(
            parse_reset("resets Dec 15, 9am", now),
            Some(Local.with_ymd_and_hms(2026, 12, 15, 9, 0, 0).unwrap())
        );
    }

    #[test]
    fn bare_numbers_are_not_times() {
        assert_eq!(
            parse_reset("limit reached until 3 files are done", at(1, 0)),
            None
        );
    }

    #[test]
    fn trailing_bare_number_does_not_mask_earlier_clock_reset() {
        let now = at(13, 0);
        assert_eq!(
            parse_reset(
                "You've hit your limit · resets 3pm. Retry until 5 attempts fail.",
                now
            ),
            Some(at(15, 0))
        );
    }
}
