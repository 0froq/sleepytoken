use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;
use walkdir::WalkDir;

use crate::agents::{Agent, UsageKind};
use crate::limits;
use crate::util;

#[derive(Debug, Clone, Default)]
pub struct Usage {
    pub left_percent: Option<f64>,
    pub resets_at: Option<DateTime<Local>>,
    pub weekly_left_percent: Option<f64>,
    pub blocked_until: Option<DateTime<Local>>,
    pub note: Option<String>,
}

impl Usage {
    pub fn min_left_percent(&self) -> Option<f64> {
        match (self.left_percent, self.weekly_left_percent) {
            (Some(p), Some(w)) => Some(p.min(w)),
            (p, w) => p.or(w),
        }
    }
}

pub fn read(agent: &Agent) -> Usage {
    match agent.usage {
        UsageKind::Codex => codex(agent),
        UsageKind::Claude => claude(agent),
        UsageKind::Agy => agy(agent),
        UsageKind::Gemini => gemini(agent),
        UsageKind::None => Usage::default(),
    }
}

fn newest_files(agent: &Agent, count: usize, days: u32) -> Vec<PathBuf> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for dir in &agent.sessions {
        let root = util::expand(&dir.dir);
        for entry in WalkDir::new(&root).max_depth(6).into_iter().flatten() {
            let path = entry.path();
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| dir.exts.iter().any(|x| x == e));
            if !ext_ok || !util::modified_within(path, days) {
                continue;
            }
            if let Ok(t) = std::fs::metadata(path).and_then(|m| m.modified()) {
                files.push((t, path.to_path_buf()));
            }
        }
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.into_iter().take(count).map(|(_, p)| p).collect()
}

fn codex(agent: &Agent) -> Usage {
    for file in newest_files(agent, 5, 14) {
        if let Some(usage) = codex_file(&file) {
            return usage;
        }
    }
    Usage::default()
}

fn codex_rate_limits_value(path: &Path) -> Option<Value> {
    let is_zst = path.extension().is_some_and(|e| e == "zst");
    if !is_zst {
        let tail = util::read_tail(path, 256 * 1024);
        if let Some(value) = tail
            .lines()
            .rev()
            .filter(|l| l.contains("\"rate_limits\""))
            .find_map(codex_rate_limits_line)
        {
            return Some(value);
        }
    }
    let text = util::read_text(path, 200 * 1024 * 1024)?;
    text.lines()
        .rev()
        .filter(|l| l.contains("\"rate_limits\""))
        .find_map(codex_rate_limits_line)
}

fn codex_has_window(limits: &Value) -> bool {
    ["primary", "secondary"].iter().any(|key| {
        limits
            .get(*key)
            .and_then(|w| w.get("used_percent"))
            .and_then(Value::as_f64)
            .is_some()
    })
}

fn codex_rate_limits_line(line: &str) -> Option<Value> {
    let value = serde_json::from_str::<Value>(line).ok()?;
    find_key(&value, "rate_limits")
        .filter(|limits| limits.is_object() && codex_has_window(limits))
        .cloned()
}

pub fn codex_file(path: &Path) -> Option<Usage> {
    let limits = codex_rate_limits_value(path)?;
    let window = |key: &str| -> Option<(f64, Option<DateTime<Local>>)> {
        let w = limits.get(key)?;
        let used = w.get("used_percent")?.as_f64()?;
        let reset = w
            .get("resets_at")
            .and_then(Value::as_i64)
            .and_then(|s| Local.timestamp_opt(s, 0).single());
        Some((used, reset))
    };
    let now = Local::now();
    let mut usage = Usage::default();
    if let Some((used, reset)) = window("primary") {
        let expired = reset.is_some_and(|r| r <= now);
        usage.left_percent = Some(if expired { 100.0 } else { 100.0 - used });
        usage.resets_at = reset.filter(|r| *r > now);
        if !expired && used >= 100.0 {
            usage.blocked_until = reset;
        }
    }
    if let Some((used, reset)) = window("secondary") {
        let expired = reset.is_some_and(|r| r <= now);
        usage.weekly_left_percent = Some(if expired { 100.0 } else { 100.0 - used });
        if !expired && used >= 100.0 {
            usage.blocked_until = reset.max(usage.blocked_until);
        }
    }
    let reached = limits
        .get("rate_limit_reached_type")
        .is_some_and(|v| !v.is_null());
    if reached && usage.blocked_until.is_none() {
        usage.blocked_until = usage.resets_at;
    }
    usage.note = Some(format!("from {}", util::tilde(path)));
    Some(usage)
}

fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            if let Some(v) = map.get(key) {
                return Some(v);
            }
            map.values().find_map(|v| find_key(v, key))
        }
        Value::Array(items) => items.iter().find_map(|v| find_key(v, key)),
        _ => None,
    }
}

fn claude(agent: &Agent) -> Usage {
    let matcher = limits::Matcher::new(&agent.limit_patterns);
    claude_files(&newest_files(agent, 6, 7), &matcher, Local::now())
}

/// The latest limit that has not reset in `files`, with the message it was read from, so
/// `note` always explains `blocked_until`.
fn claude_files(files: &[PathBuf], matcher: &limits::Matcher, now: DateTime<Local>) -> Usage {
    let mut usage = Usage::default();
    for file in files {
        if let Some((reset, note)) = claude_file(file, matcher, now)
            && usage.blocked_until.is_none_or(|latest| reset > latest)
        {
            usage.blocked_until = Some(reset);
            usage.note = Some(note);
        }
    }
    usage
}

fn claude_file(
    path: &Path,
    matcher: &limits::Matcher,
    now: DateTime<Local>,
) -> Option<(DateTime<Local>, String)> {
    let tail = util::read_tail(path, 256 * 1024);
    let fallback_time = util::mtime(path).unwrap_or(now);
    for line in tail.lines().rev().take(400) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let is_error = value
            .get("isApiErrorMessage")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || value.get("error").is_some_and(|v| !v.is_null());
        if !is_error {
            // A non-error assistant reply after an earlier limit error means the limit cleared.
            if value.get("type").and_then(Value::as_str) == Some("assistant") {
                break;
            }
            continue;
        }
        let text = message_text(&value);
        if text.len() > 400 || !matcher.hit(&text, limits::ExitStatus::Failed, text.len() as u64) {
            continue;
        }
        let event_time = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Local))
            .unwrap_or(fallback_time);
        if let Some(reset) = limits::parse_reset(&text, event_time)
            && reset > now
        {
            return Some((reset, util::cut(&text, 80)));
        }
        break;
    }
    None
}

fn message_text(value: &Value) -> String {
    let content = value.pointer("/message/content");
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// Gemini CLI keeps no quota or reset time on disk (the numbers come from the API when you run /stats), but it does
/// record every model reply with a timestamp in its session files. With the daily request limit of your account
/// (`daily_requests`) the replies of the last 24 hours give an estimate of what is left.
fn gemini(agent: &Agent) -> Usage {
    let Some(limit) = agent.daily_requests.filter(|l| *l > 0) else {
        return Usage::default();
    };
    let since = Local::now() - chrono::Duration::hours(24);
    let mut seen = HashSet::new();
    // A session file that can't be read would count as zero replies and overstate what is left, so then give no estimate.
    let unread = || Usage {
        note: Some("could not read every Gemini session file, so no estimate".into()),
        ..Usage::default()
    };
    for dir in &agent.sessions {
        let root = util::expand(&dir.dir);
        match std::fs::metadata(&root) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return unread(),
        }
        for entry in WalkDir::new(&root).max_depth(6) {
            let Ok(entry) = entry else {
                return unread();
            };
            let path = entry.path();
            let is_session = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "json" || e == "jsonl")
                && path.components().any(|c| c.as_os_str() == "chats");
            if !is_session {
                continue;
            }
            let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) else {
                return unread();
            };
            if DateTime::<Local>::from(modified) < Local::now() - chrono::Duration::days(2) {
                continue;
            }
            let Some(text) = util::read_text(path, 64 * 1024 * 1024) else {
                return unread();
            };
            if !gemini_replies(&text, &path.to_string_lossy(), since, &mut seen) {
                return unread();
            }
        }
    }
    gemini_usage(seen.len() as u64, limit)
}

/// Collects the ids of the model replies in one session file that are newer than `since`. Older Gemini CLI versions
/// write one JSON object with a `messages` array, newer ones one message per line. Returns false when the file looks
/// half-written (Gemini rewrites old-style files in place), since counting it would understate the replies.
pub fn gemini_replies(
    text: &str,
    tag: &str,
    since: DateTime<Local>,
    seen: &mut HashSet<String>,
) -> bool {
    fn take(msg: &Value, since: DateTime<Local>, seen: &mut HashSet<String>, fallback: String) {
        if msg.get("type").and_then(Value::as_str) != Some("gemini") {
            return;
        }
        let recent = msg
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|t| t >= since);
        if recent {
            let id = msg.get("id").and_then(Value::as_str).map(str::to_string);
            seen.insert(id.unwrap_or(fallback));
        }
    }
    let mut values: Vec<Value> = Vec::new();
    if let Ok(whole) = serde_json::from_str::<Value>(text) {
        values.push(whole);
    } else {
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        for (i, line) in lines.iter().enumerate() {
            match serde_json::from_str(line) {
                Ok(value) => values.push(value),
                // Only the last line may be cut off, while a new message is being appended.
                Err(_) if i + 1 == lines.len() => {}
                Err(_) => return false,
            }
        }
        if values.is_empty() {
            return false;
        }
    }
    for (n, value) in values.iter().enumerate() {
        match value.get("messages").and_then(Value::as_array) {
            Some(messages) => {
                for (i, m) in messages.iter().enumerate() {
                    take(m, since, seen, format!("{tag}:{n}:{i}"));
                }
            }
            None => take(value, since, seen, format!("{tag}:{n}")),
        }
    }
    true
}

pub fn gemini_usage(used: u64, limit: u64) -> Usage {
    let left = (100.0 - used as f64 * 100.0 / limit as f64).clamp(0.0, 100.0);
    Usage {
        left_percent: Some(left),
        note: Some(format!(
            "about {used} of {limit} requests in the last 24 hours, counted from its session files"
        )),
        ..Usage::default()
    }
}

fn agy(agent: &Agent) -> Usage {
    let Some(bin) = agent
        .path
        .as_deref()
        .or_else(|| agent.command.first().map(Path::new))
    else {
        return Usage::default();
    };
    let mut cmd = Command::new(bin);
    cmd.args(["usage", "--json"]);
    let Some(out) = util::run_capture(&mut cmd, Duration::from_secs(10)) else {
        return Usage::default();
    };
    if !out.ok {
        return Usage::default();
    }
    agy_json(&out.stdout, model_arg(&agent.command), Local::now()).unwrap_or_default()
}

fn model_arg(command: &[String]) -> Option<&str> {
    let mut iter = command.iter();
    while let Some(arg) = iter.next() {
        if arg == "--model" {
            return iter.next().map(String::as_str);
        }
        if let Some(val) = arg.strip_prefix("--model=") {
            return Some(val);
        }
    }
    None
}

fn select_agy_group<'a>(
    groups: &'a [Value],
    model: Option<&str>,
    now: DateTime<Local>,
) -> Option<&'a Value> {
    if let Some(m) = model {
        let needle = m.to_ascii_lowercase();
        let by_text = groups.iter().find(|g| {
            let desc = g
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let name = g
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            desc.contains(&needle) || name.contains(&needle)
        });
        if by_text.is_some() {
            return by_text;
        }
        let family = if needle.contains("claude") || needle.contains("gpt") {
            Some(("claude", "gpt"))
        } else if needle.contains("gemini") {
            Some(("gemini", "gemini"))
        } else {
            None
        };
        if let Some((a, b)) = family
            && let Some(g) = groups.iter().find(|g| {
                let name = g
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                name.contains(a) || name.contains(b)
            })
        {
            return Some(g);
        }
    }

    let mut best: Option<&Value> = None;
    let mut best_min = f64::INFINITY;
    for g in groups {
        let min_left = g
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| parse_agy_bucket(b, now).map(|(left, _, _)| left))
            .fold(f64::INFINITY, f64::min);
        if best.is_none() || min_left < best_min {
            best = Some(g);
            best_min = min_left;
        }
    }
    best.or_else(|| groups.first())
}

fn parse_agy_bucket(
    bucket: &Value,
    now: DateTime<Local>,
) -> Option<(f64, Option<DateTime<Local>>, bool)> {
    let frac = bucket.get("remaining_fraction")?.as_f64()?;
    let left = frac.clamp(0.0, 1.0) * 100.0;
    let reset = bucket
        .get("reset_time")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Local));
    let expired = reset.is_some_and(|r| r <= now);
    Some((if expired { 100.0 } else { left }, reset, expired))
}

pub fn agy_json(text: &str, model: Option<&str>, now: DateTime<Local>) -> Option<Usage> {
    let value: Value = serde_json::from_str(text).ok()?;
    if let Some(status) = value.get("status").and_then(Value::as_str)
        && status != "SUCCESS"
    {
        return None;
    }
    let groups = value.pointer("/command/data/groups")?.as_array()?;
    if groups.is_empty() {
        return None;
    }
    let group = select_agy_group(groups, model, now)?;
    let buckets = group.get("buckets")?.as_array()?;

    let mut usage = Usage::default();
    let primary = buckets
        .iter()
        .find(|b| b.get("window").and_then(Value::as_str) == Some("5h"))
        .or_else(|| {
            buckets
                .iter()
                .find(|b| b.get("window").and_then(Value::as_str) != Some("weekly"))
        });
    if let Some(b) = primary
        && let Some((left, reset, expired)) = parse_agy_bucket(b, now)
    {
        usage.left_percent = Some(left);
        usage.resets_at = reset.filter(|r| *r > now);
        if !expired && left <= 0.0 {
            usage.blocked_until = reset;
        }
    }

    if let Some(b) = buckets
        .iter()
        .find(|b| b.get("window").and_then(Value::as_str) == Some("weekly"))
        && let Some((left, reset, expired)) = parse_agy_bucket(b, now)
    {
        usage.weekly_left_percent = Some(left);
        if !expired && left <= 0.0 {
            usage.blocked_until = reset.max(usage.blocked_until);
        }
    }

    usage.note = Some(match group.get("name").and_then(Value::as_str) {
        Some(name) if !name.is_empty() => format!("from agy usage ({name})"),
        _ => "from agy usage".into(),
    });
    (usage.left_percent.is_some() || usage.weekly_left_percent.is_some()).then_some(usage)
}

/// A reset time as a clock time today, and with its day otherwise: a weekly window that
/// resets on Wednesday reads `Wed 09:00`, not a bare `09:00` that looks like this morning.
fn reset_clock(at: DateTime<Local>, now: DateTime<Local>) -> String {
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%a %H:%M").to_string()
    }
}

pub fn usage_line(agent: &crate::agents::Agent, usage: &Usage) -> String {
    let now = Local::now();
    let mut s = if let Some(until) = usage.blocked_until.filter(|u| *u > now) {
        let wait = crate::schedule::format_span(until - now);
        format!(
            "{} {}",
            crate::ui::bar(Some(0.0), 12),
            crate::ui::moon(&format!(
                "at its limit until {} (in {wait})",
                reset_clock(until, now)
            ))
        )
    } else {
        // With only the weekly window known, as for a Codex session with no `primary` window,
        // the bar shows that number, as the reserve uses it.
        let shown = match (usage.left_percent, usage.weekly_left_percent) {
            (Some(left), _) => Some((left, "left")),
            (None, Some(week)) => Some((week, "left this week")),
            (None, None) => None,
        };
        match shown {
            Some((left, what)) => {
                let mut line = format!("{} {:>3.0}% {what}", crate::ui::bar(Some(left), 12), left);
                if let Some(r) = usage.resets_at {
                    let wait = crate::schedule::format_span(r - now);
                    line.push_str(&crate::ui::dim(&format!(
                        " · resets {} (in {wait})",
                        reset_clock(r, now)
                    )));
                }
                if usage.left_percent.is_some()
                    && let Some(w) = usage.weekly_left_percent
                {
                    line.push_str(&crate::ui::dim(&format!(" · week {w:.0}% left")));
                }
                line
            }
            None => format!(
                "{} {}",
                crate::ui::dim("············"),
                crate::ui::dim(&format!(
                    "no usage report · runs until {} says stop",
                    agent.name
                ))
            ),
        }
    };
    if let Some(reserve) = agent.reserve_percent.filter(|r| *r > 0.0) {
        s.push_str(&crate::ui::dim(&format!(
            " · reserve {}%",
            crate::util::set_percent(reserve)
        )));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_line_shows_reserve_across_blocked_and_unavailable_branches() {
        let mut agent = Agent {
            name: "codex".into(),
            path: None,
            like: None,
            env: Vec::new(),
            command: vec![],
            usage: UsageKind::Codex,
            limit_patterns: vec![],
            sessions: vec![],
            reserve_percent: Some(25.0),
            daily_requests: None,
            stop: None,
        };
        let blocked = Usage {
            left_percent: Some(0.0),
            blocked_until: Some(Local::now() + chrono::Duration::minutes(45)),
            ..Usage::default()
        };
        let blocked_line = usage_line(&agent, &blocked);
        assert!(blocked_line.contains("at its limit until"));
        assert!(blocked_line.contains("reserve 25%"));

        let unavailable = Usage::default();
        let unavail_line = usage_line(&agent, &unavailable);
        assert!(unavail_line.contains("no usage report"));
        assert!(unavail_line.contains("reserve 25%"));
        agent.reserve_percent = Some(12.5);
        assert!(usage_line(&agent, &unavailable).contains("reserve 12.5%"));

        agent.reserve_percent = Some(0.0);
        assert!(!usage_line(&agent, &unavailable).contains("reserve"));
    }

    #[test]
    fn a_reset_on_another_day_names_the_day() {
        let agent = Agent {
            name: "codex".into(),
            path: None,
            like: None,
            env: Vec::new(),
            command: vec![],
            usage: UsageKind::Codex,
            limit_patterns: vec![],
            sessions: vec![],
            reserve_percent: None,
            daily_requests: None,
            stop: None,
        };
        let later = Local::now() + chrono::Duration::days(3);
        let blocked = Usage {
            left_percent: Some(80.0),
            weekly_left_percent: Some(0.0),
            blocked_until: Some(later),
            ..Usage::default()
        };
        let line = crate::ui::shown(&usage_line(&agent, &blocked));
        let day = later.format("%a %H:%M").to_string();
        assert!(line.contains(&format!("until {day}")), "{line}");

        let now = Local::now();
        assert_eq!(reset_clock(now, now), now.format("%H:%M").to_string());
    }

    #[test]
    fn only_a_weekly_number_draws_the_bar_from_it() {
        let agent = Agent {
            name: "codex".into(),
            path: None,
            like: None,
            env: Vec::new(),
            command: vec![],
            usage: UsageKind::Codex,
            limit_patterns: vec![],
            sessions: vec![],
            reserve_percent: None,
            daily_requests: None,
            stop: None,
        };
        let weekly_only = Usage {
            weekly_left_percent: Some(60.0),
            ..Usage::default()
        };
        let line = crate::ui::shown(&usage_line(&agent, &weekly_only));
        assert!(line.contains("60% left this week"), "{line}");
        assert!(!line.contains("no usage report"), "{line}");
        assert!(line.contains(&"█".repeat(7)), "{line}");
    }

    #[test]
    fn reads_codex_rate_limits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rollout.jsonl");
        let future = Local::now().timestamp() + 3600;
        let week = Local::now().timestamp() + 86_400;
        std::fs::write(
            &file,
            format!(
                "{{\"type\":\"session_meta\"}}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"primary\":{{\"used_percent\":44.0,\"window_minutes\":300,\"resets_at\":{future}}},\"secondary\":{{\"used_percent\":7.0,\"resets_at\":{week}}},\"rate_limit_reached_type\":null}}}}}}\n"
            ),
        )
        .unwrap();
        let usage = codex_file(&file).unwrap();
        assert_eq!(usage.left_percent, Some(56.0));
        assert_eq!(usage.weekly_left_percent, Some(93.0));
        assert!(usage.blocked_until.is_none());
        assert_eq!(usage.resets_at.unwrap().timestamp(), future);
    }

    #[test]
    fn codex_full_window_blocks_until_reset() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rollout.jsonl");
        let future = Local::now().timestamp() + 600;
        std::fs::write(
            &file,
            format!("{{\"rate_limits\":{{\"primary\":{{\"used_percent\":100.0,\"resets_at\":{future}}}}}}}\n"),
        )
        .unwrap();
        let usage = codex_file(&file).unwrap();
        assert_eq!(usage.blocked_until.unwrap().timestamp(), future);
    }

    #[test]
    fn codex_skips_non_object_rate_limits_after_blocked_window() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rollout.jsonl");
        let future = Local::now().timestamp() + 600;
        let week = future + 86_400;
        for padding in [0, 256 * 1024] {
            std::fs::write(
                &file,
                format!(
                    "{{\"rate_limits\":{{\"primary\":{{\"used_percent\":25.0,\"resets_at\":{future}}}}}}}\n\
                     {{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"primary\":{{\"used_percent\":100.0,\"resets_at\":{future}}},\"secondary\":{{\"used_percent\":7.0,\"resets_at\":{week}}}}}}}}}\n\
                     {{\"pad\":\"{}\"}}\n\
                     {{\"message\":\"rate_limits\"}}\n\
                     {{\"rate_limits\":[]}}\n\
                     {{\"rate_limits\":false}}\n\
                     {{\"rate_limits\":1}}\n\
                     {{\"rate_limits\":\"unknown\"}}\n\
                     {{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":null}}}}\n",
                    "x".repeat(padding)
                ),
            )
            .unwrap();
            let usage = codex_file(&file).unwrap();
            assert_eq!(usage.left_percent, Some(0.0));
            assert_eq!(usage.weekly_left_percent, Some(93.0));
            assert_eq!(usage.resets_at.unwrap().timestamp(), future);
            assert_eq!(usage.blocked_until.unwrap().timestamp(), future);
        }
    }

    #[test]
    fn codex_returns_none_without_rate_limits_object() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rollout.jsonl");
        for line in [
            r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":null}}"#,
            r#"{"rate_limits":[]}"#,
            r#"{"rate_limits":false}"#,
            r#"{"rate_limits":1}"#,
            r#"{"rate_limits":"unknown"}"#,
            r#"{"message":"rate_limits"}"#,
        ] {
            std::fs::write(&file, line).unwrap();
            assert!(codex_file(&file).is_none(), "{line}");
        }
    }

    #[test]
    fn reads_agy_usage_json() {
        let now = Local::now();
        let reset_5h = (now + chrono::Duration::hours(4)).to_rfc3339();
        let reset_week = (now + chrono::Duration::days(6)).to_rfc3339();
        let payload = serde_json::json!({
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "description": "Models within this group: Gemini 4 Neon, Gemini 4 Carbon",
                            "buckets": [
                                {
                                    "id": "gemini-weekly",
                                    "window": "weekly",
                                    "remaining_fraction": 0.97,
                                    "reset_time": reset_week
                                },
                                {
                                    "id": "gemini-5h",
                                    "window": "5h",
                                    "remaining_fraction": 0.94,
                                    "reset_time": reset_5h
                                }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "description": "Models within this group: Claude Opus 5.5, Claude Sonnet 5.5",
                            "buckets": [
                                {
                                    "id": "3p-weekly",
                                    "window": "weekly",
                                    "remaining_fraction": 1.0
                                },
                                {
                                    "id": "3p-5h",
                                    "window": "5h",
                                    "remaining_fraction": 1.0
                                }
                            ]
                        }
                    ]
                }
            }
        });
        let usage = agy_json(&payload.to_string(), None, now).unwrap();
        assert!((usage.left_percent.unwrap() - 94.0).abs() < 0.01);
        assert!((usage.weekly_left_percent.unwrap() - 97.0).abs() < 0.01);
        assert!(usage.resets_at.is_some());
        assert!(usage.blocked_until.is_none());
    }

    #[test]
    fn agy_full_window_blocks_until_reset() {
        let now = Local::now();
        let future = (now + chrono::Duration::minutes(30)).to_rfc3339();
        let past = (now - chrono::Duration::minutes(10)).to_rfc3339();
        let blocked_payload = serde_json::json!({
            "status": "SUCCESS",
            "command": {
                "data": {
                    "groups": [{
                        "name": "Gemini Models",
                        "buckets": [
                            {"window": "5h", "remaining_fraction": 0.0, "reset_time": future},
                            {"window": "weekly", "remaining_fraction": 0.5, "reset_time": future}
                        ]
                    }]
                }
            }
        });
        let usage = agy_json(&blocked_payload.to_string(), None, now).unwrap();
        assert_eq!(usage.left_percent, Some(0.0));
        assert!(usage.blocked_until.is_some());

        let expired_payload = serde_json::json!({
            "status": "SUCCESS",
            "command": {
                "data": {
                    "groups": [{
                        "name": "Gemini Models",
                        "buckets": [
                            {"window": "5h", "remaining_fraction": 0.0, "reset_time": past}
                        ]
                    }]
                }
            }
        });
        let usage = agy_json(&expired_payload.to_string(), None, now).unwrap();
        assert_eq!(usage.left_percent, Some(100.0));
        assert!(usage.blocked_until.is_none());
    }

    #[test]
    fn agy_selects_group_by_model_flag() {
        let now = Local::now();
        let payload = serde_json::json!({
            "status": "SUCCESS",
            "command": {
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "description": "Models within this group: Gemini 4 Neon",
                            "buckets": [{"window": "5h", "remaining_fraction": 0.40}]
                        },
                        {
                            "name": "Claude and GPT models",
                            "description": "Models within this group: Claude Opus 5.5, Claude Sonnet 5.5",
                            "buckets": [{"window": "5h", "remaining_fraction": 0.85}]
                        }
                    ]
                }
            }
        });
        let cmd = vec![
            "agy".into(),
            "--model".into(),
            "claude-opus-5.5".into(),
            "-p".into(),
            "{prompt}".into(),
        ];
        let model = model_arg(&cmd);
        assert_eq!(model, Some("claude-opus-5.5"));
        let usage = agy_json(&payload.to_string(), model, now).unwrap();
        assert!((usage.left_percent.unwrap() - 85.0).abs() < 0.01);
        assert_eq!(
            usage.note.as_deref(),
            Some("from agy usage (Claude and GPT models)")
        );
    }

    #[test]
    fn codex_reads_rate_limits_from_tail_without_loading_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("large-rollout.jsonl");
        let future = Local::now().timestamp() + 1800;
        let mut body = String::new();
        for i in 0..4000 {
            body.push_str(&format!(
                "{{\"type\":\"noise\",\"i\":{i},\"pad\":\"{}\"}}\n",
                "a".repeat(80)
            ));
        }
        body.push_str(&format!(
            "{{\"rate_limits\":{{\"primary\":{{\"used_percent\":25.0,\"resets_at\":{future}}}}}}}\n"
        ));
        std::fs::write(&file, body).unwrap();
        let usage = codex_file(&file).unwrap();
        assert_eq!(usage.left_percent, Some(75.0));
        assert_eq!(usage.resets_at.unwrap().timestamp(), future);
    }

    #[test]
    fn claude_ignores_stale_clock_limit_from_yesterday() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session.jsonl");
        let now = Local.with_ymd_and_hms(2026, 12, 9, 10, 0, 0).unwrap();
        let yesterday = Local
            .with_ymd_and_hms(2026, 12, 8, 14, 0, 0)
            .unwrap()
            .to_rfc3339();
        std::fs::write(
            &file,
            format!(
                "{{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"timestamp\":\"{yesterday}\",\"message\":{{\"content\":\"You've hit your limit · resets 5pm\"}}}}\n"
            ),
        )
        .unwrap();
        let matcher = limits::Matcher::new(&[]);
        assert!(claude_file(&file, &matcher, now).is_none());
    }

    #[test]
    fn claude_blocks_when_recent_limit_is_still_in_future() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session.jsonl");
        let now = Local.with_ymd_and_hms(2026, 12, 9, 14, 30, 0).unwrap();
        let earlier = Local
            .with_ymd_and_hms(2026, 12, 9, 14, 0, 0)
            .unwrap()
            .to_rfc3339();
        std::fs::write(
            &file,
            format!(
                "{{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"timestamp\":\"{earlier}\",\"message\":{{\"content\":\"You've hit your limit · resets 5pm\"}}}}\n"
            ),
        )
        .unwrap();
        let matcher = limits::Matcher::new(&[]);
        let (reset, _) = claude_file(&file, &matcher, now).unwrap();
        assert_eq!(
            reset,
            Local.with_ymd_and_hms(2026, 12, 9, 17, 0, 0).unwrap()
        );
    }

    #[test]
    fn claude_note_comes_from_the_limit_that_sets_blocked_until() {
        let dir = tempfile::tempdir().unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 14, 19, 0, 0).unwrap();
        let at = Local
            .with_ymd_and_hms(2026, 12, 14, 18, 0, 0)
            .unwrap()
            .to_rfc3339();
        let limit = |name: &str, text: &str| {
            let file = dir.path().join(name);
            std::fs::write(
                &file,
                format!(
                    "{{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"timestamp\":\"{at}\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n"
                ),
            )
            .unwrap();
            file
        };
        let five_hour = limit("older.jsonl", "You have hit your limit · resets 11pm");
        let weekly = limit("newer.jsonl", "Weekly limit reached ∙ resets Dec 18, 9am");
        let matcher = limits::Matcher::new(&[]);
        let weekly_reset = Local.with_ymd_and_hms(2026, 12, 18, 9, 0, 0).unwrap();

        // Newest file first, as newest_files lists them; the weekly limit is in either one.
        for files in [[weekly.clone(), five_hour.clone()], [five_hour, weekly]] {
            let usage = claude_files(&files, &matcher, now);
            assert_eq!(usage.blocked_until, Some(weekly_reset));
            assert_eq!(
                usage.note.as_deref(),
                Some("Weekly limit reached ∙ resets Dec 18, 9am")
            );
        }
    }

    #[test]
    fn agy_ignores_expired_zero_group_when_picking_most_constrained() {
        let now = Local::now();
        let past = (now - chrono::Duration::minutes(10)).to_rfc3339();
        let future = (now + chrono::Duration::minutes(30)).to_rfc3339();
        let payload = serde_json::json!({
            "status": "SUCCESS",
            "command": {
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"window": "5h", "remaining_fraction": 0.0, "reset_time": past}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"window": "5h", "remaining_fraction": 0.01, "reset_time": future}
                            ]
                        }
                    ]
                }
            }
        });
        let usage = agy_json(&payload.to_string(), None, now).unwrap();
        assert!((usage.left_percent.unwrap() - 1.0).abs() < 0.01);
        assert_eq!(
            usage.note.as_deref(),
            Some("from agy usage (Claude and GPT models)")
        );
    }

    #[test]
    fn min_left_percent_checks_both_windows() {
        let u = |p, w| Usage {
            left_percent: p,
            weekly_left_percent: w,
            ..Usage::default()
        };
        assert_eq!(u(Some(80.0), Some(0.5)).min_left_percent(), Some(0.5));
        assert_eq!(u(Some(12.0), Some(50.0)).min_left_percent(), Some(12.0));
        assert_eq!(u(None, Some(0.8)).min_left_percent(), Some(0.8));
        assert_eq!(u(Some(5.0), None).min_left_percent(), Some(5.0));
        assert_eq!(u(None, None).min_left_percent(), None);
    }

    #[test]
    fn claude_ignores_limit_after_subsequent_assistant_reply() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session.jsonl");
        let now = Local.with_ymd_and_hms(2026, 12, 9, 14, 30, 0).unwrap();
        let earlier = Local
            .with_ymd_and_hms(2026, 12, 9, 14, 0, 0)
            .unwrap()
            .to_rfc3339();
        let later = Local
            .with_ymd_and_hms(2026, 12, 9, 14, 20, 0)
            .unwrap()
            .to_rfc3339();
        std::fs::write(
            &file,
            format!(
                "{{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"timestamp\":\"{earlier}\",\"message\":{{\"content\":\"You've hit your limit · resets 5pm\"}}}}\n{{\"type\":\"assistant\",\"timestamp\":\"{later}\",\"message\":{{\"content\":\"Back online and ready to help.\"}}}}\n"
            ),
        )
        .unwrap();
        let matcher = limits::Matcher::new(&[]);
        assert!(claude_file(&file, &matcher, now).is_none());
    }

    fn gemini_agent(root: &Path, daily: Option<u64>) -> Agent {
        Agent {
            name: "gemini".into(),
            command: vec!["gemini".into()],
            limit_patterns: vec![],
            sessions: vec![crate::agents::SessionDir {
                dir: root.to_string_lossy().into_owned(),
                exts: vec!["json".into()],
                contains: None,
            }],
            usage: UsageKind::Gemini,
            reserve_percent: None,
            daily_requests: daily,
            stop: None,
            path: None,
            like: None,
            env: Vec::new(),
        }
    }

    #[test]
    fn gemini_counts_replies_of_the_last_day_from_both_file_formats() {
        let now = Local::now();
        let ts = |h: i64| (now - chrono::Duration::hours(h)).to_rfc3339();
        let since = now - chrono::Duration::hours(24);
        let mut seen = HashSet::new();
        // older versions: one JSON object with all messages
        let old = serde_json::json!({"sessionId": "a", "messages": [
            {"id": "1", "timestamp": ts(2), "type": "user", "content": "hi"},
            {"id": "2", "timestamp": ts(2), "type": "gemini", "content": "ok", "tokens": {"total": 10}},
            {"id": "3", "timestamp": ts(30), "type": "gemini", "content": "yesterday"},
        ]});
        assert!(gemini_replies(&old.to_string(), "a.json", since, &mut seen));
        assert_eq!(seen.len(), 1);
        // newer versions: one message per line, with metadata lines and a rewritten message
        let new = format!(
            "{}
{}
{}
{}
{}
not json
",
            serde_json::json!({"sessionId": "b", "projectHash": "h"}),
            serde_json::json!({"id": "4", "timestamp": ts(1), "type": "gemini", "content": "a"}),
            serde_json::json!({"id": "5", "timestamp": ts(1), "type": "gemini", "content": "b"}),
            serde_json::json!({"id": "5", "timestamp": ts(1), "type": "gemini", "content": "b again"}),
            serde_json::json!({"$set": {"lastUpdated": ts(0)}}),
        );
        assert!(gemini_replies(&new, "b.jsonl", since, &mut seen));
        assert_eq!(seen.len(), 3, "ids 2, 4 and 5; the repeated id counts once");
    }

    #[test]
    fn gemini_gives_up_on_a_half_written_old_style_session() {
        let since = Local::now() - chrono::Duration::hours(24);
        let ts = Local::now().to_rfc3339();
        let old = serde_json::json!({"sessionId": "a", "messages": [
            {"id": "1", "timestamp": ts, "type": "gemini", "content": "ok"},
        ]});
        let compact = old.to_string();
        let pretty = serde_json::to_string_pretty(&old).unwrap();
        for cut in [
            &compact[..compact.len() / 2],
            &pretty[..pretty.len() / 2],
            "",
        ] {
            let mut seen = HashSet::new();
            assert!(!gemini_replies(cut, "a.json", since, &mut seen), "{cut:?}");
        }
    }

    #[test]
    fn gemini_usage_is_an_estimate_from_the_daily_limit() {
        let usage = gemini_usage(250, 1000);
        assert_eq!(usage.left_percent, Some(75.0));
        assert!(usage.blocked_until.is_none() && usage.resets_at.is_none());
        assert!(usage.note.unwrap().contains("250 of 1000"));
        assert_eq!(gemini_usage(1200, 1000).left_percent, Some(0.0));
    }

    #[test]
    fn gemini_reads_session_files_only_when_a_daily_limit_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let chats = dir.path().join("abc123").join("chats");
        std::fs::create_dir_all(&chats).unwrap();
        let ts = Local::now().to_rfc3339();
        let messages: Vec<Value> = (0..40)
            .map(|i| serde_json::json!({"id": format!("m{i}"), "timestamp": ts, "type": "gemini", "content": "x"}))
            .collect();
        let body = serde_json::json!({"sessionId": "s", "messages": messages}).to_string();
        std::fs::write(chats.join("session-1.json"), &body).unwrap();
        // a file outside a chats folder is not a session
        std::fs::write(dir.path().join("abc123").join("other.json"), &body).unwrap();
        let usage = gemini(&gemini_agent(dir.path(), Some(100)));
        assert_eq!(usage.left_percent, Some(60.0));
        assert!(
            gemini(&gemini_agent(dir.path(), None))
                .left_percent
                .is_none()
        );
        // a session that can't be read gives no estimate rather than too much left
        std::fs::create_dir(chats.join("session-2.json")).unwrap();
        let usage = gemini(&gemini_agent(dir.path(), Some(100)));
        assert!(usage.left_percent.is_none());
        assert!(usage.note.unwrap().contains("could not read"));
    }

    #[test]
    fn two_accounts_of_one_agent_read_their_own_limits() {
        let tmp = tempfile::tempdir().unwrap();
        let (a_dir, b_dir) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir_all(a_dir.join("projects/p")).unwrap();
        std::fs::create_dir_all(b_dir.join("projects/p")).unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 9, 14, 30, 0).unwrap();
        let at = Local
            .with_ymd_and_hms(2026, 12, 9, 14, 0, 0)
            .unwrap()
            .to_rfc3339();
        // Only account `a` ran out.
        std::fs::write(
            a_dir.join("projects/p/s.jsonl"),
            format!(
                "{{\"type\":\"assistant\",\"isApiErrorMessage\":true,\"timestamp\":\"{at}\",\"message\":{{\"content\":\"You've hit your limit · resets 5pm\"}}}}\n"
            ),
        )
        .unwrap();
        std::fs::write(b_dir.join("projects/p/s.jsonl"), "{\"type\":\"user\"}\n").unwrap();
        let cfg: crate::config::Config = toml::from_str(&format!(
            "[agents.a]\nlike = \"claude\"\nconfig_dir = '{}'\n\
             [agents.b]\nlike = \"claude\"\nconfig_dir = '{}'\n",
            a_dir.display(),
            b_dir.display()
        ))
        .unwrap();
        let agents = crate::agents::all(&cfg);
        let find = |n: &str| agents.iter().find(|a| a.name == n).unwrap();
        let (a, b) = (find("a"), find("b"));
        let seen = |agent: &Agent| newest_files(agent, 6, 7);
        assert_eq!(seen(a), [a_dir.join("projects/p/s.jsonl")]);
        assert_eq!(seen(b), [b_dir.join("projects/p/s.jsonl")]);
        let matcher = |agent: &Agent| limits::Matcher::new(&agent.limit_patterns);
        let blocked_a = claude_files(&seen(a), &matcher(a), now);
        let blocked_b = claude_files(&seen(b), &matcher(b), now);
        assert_eq!(
            blocked_a.blocked_until,
            Some(Local.with_ymd_and_hms(2026, 12, 9, 17, 0, 0).unwrap())
        );
        assert_eq!(blocked_b.blocked_until, None);
        // And a night keeps one state per agent name, so the two never share a limit.
        assert_ne!(a.name, b.name);
        assert_ne!(a.env, b.env);
    }

    #[test]
    fn codex_file_skips_empty_or_null_rate_limits_entries() {
        let dir = tempfile::tempdir().unwrap();
        let future = (Local::now() + chrono::Duration::hours(2)).timestamp();
        let file = dir.path().join("rollout.jsonl");
        std::fs::write(
            &file,
            format!(
                "{{\"rate_limits\":{{\"primary\":{{\"used_percent\":100.0,\"resets_at\":{future}}}}}}}\n\
                 {{\"rate_limits\":{{}}}}\n\
                 {{\"rate_limits\":{{\"primary\":null,\"secondary\":null}}}}\n"
            ),
        )
        .unwrap();
        let usage = codex_file(&file).expect("should fall back to earlier valid rate_limits");
        assert_eq!(usage.left_percent, Some(0.0));
        assert!(usage.blocked_until.is_some());

        let only_empty = dir.path().join("empty.jsonl");
        std::fs::write(
            &only_empty,
            "{\"rate_limits\":{\"primary\":null,\"secondary\":null}}\n",
        )
        .unwrap();
        assert!(codex_file(&only_empty).is_none());
    }
}
