use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{DateTime, Local};
use regex::Regex;

use crate::agents::Agent;
use crate::config::Config;
use crate::ideas;
use crate::report::count;

pub mod notes;
pub mod opencode;
pub mod org;
pub mod repos;
pub mod sessions;
pub mod trackers;

#[derive(Debug, Clone)]
pub struct Item {
    pub source: String,
    pub location: String,
    pub text: String,
    pub when: DateTime<Local>,
    pub repo: Option<PathBuf>,
    pub weight: f64,
    pub ended_with: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SourceReport {
    pub name: String,
    pub items: usize,
    pub note: String,
}

pub fn collect(cfg: &Config, agents: &[Agent]) -> (Vec<Item>, Vec<SourceReport>) {
    let mut items = Vec::new();
    let mut reports = Vec::new();
    let mut add = |name: &str, found: Vec<Item>, note: String| {
        reports.push(SourceReport {
            name: name.to_string(),
            items: found.len(),
            note,
        });
        items.extend(found);
    };

    for agent in agents {
        if !reads_sessions(cfg, agent) {
            continue;
        }
        let (found, files, problems) = sessions::read_agent(agent, cfg.days(), &cfg.out_dir());
        if files > 0 || !problems.is_empty() {
            let mut note = vec![count(files, "file", "files")];
            note.extend(problems);
            add(&format!("{} sessions", agent.name), found, note.join(" · "));
        }
    }

    let repo_list = repos::discover(cfg);
    if cfg.source_on("markdown") {
        let (found, files) = notes::markdown(cfg, &repo_list);
        if files > 0 {
            add("markdown notes", found, count(files, "file", "files"));
        }
    }
    if cfg.source_on("org") {
        let (found, files) = org::org(cfg);
        if files > 0 {
            add("org notes", found, count(files, "file", "files"));
        }
    }
    if cfg.source_on("bear")
        && let Some((found, n)) = notes::bear()
    {
        add("Bear", found, count(n, "note", "notes"));
    }
    if cfg.source_on("apple-notes")
        && let Some((found, n)) = notes::apple_notes()
    {
        add("Apple Notes", found, count(n, "note", "notes"));
    }
    if cfg.source_on("apple-reminders")
        && let Some((found, n)) = notes::apple_reminders()
    {
        add("Apple Reminders", found, count(n, "reminder", "reminders"));
    }
    if cfg.source_on("repos") && !repo_list.is_empty() {
        let found = repos::todos(&repo_list, cfg.days());
        add(
            "TODO comments",
            found,
            count(repo_list.len(), "repo", "repos"),
        );
        let (found, n) = repos::aider(&repo_list, cfg.days());
        if n > 0 {
            add("aider history", found, count(n, "repo", "repos"));
        }
    }
    if cfg.source_on("github")
        && let Some(found) = trackers::github(&repo_list)
    {
        add("GitHub issues", found, "assigned or opened by you".into());
    }
    if cfg.source_on("notion")
        && let Some(found) = trackers::notion()
    {
        add("Notion", found, "recent pages".into());
    }
    if cfg.source_on("linear")
        && let Some(found) = trackers::linear()
    {
        add("Linear", found, "assigned to you".into());
    }
    if cfg.source_on("jira")
        && let Some(found) = trackers::jira()
    {
        add("Jira", found, "assigned to you".into());
    }
    // A line already read by a notes source is not counted again as a TODO comment.
    let noted: std::collections::HashSet<String> = items
        .iter()
        .filter(|i| i.source != "TODO comment")
        .map(|i| i.location.clone())
        .collect();
    items.retain(|i| i.source != "TODO comment" || !noted.contains(&i.location));
    (items, reports)
}

/// Whether `ideas` and `run` read `agent`'s sessions; `config` names the same ones. An empty
/// `sessions` list turns them off, OpenCode's databases included.
pub fn reads_sessions(cfg: &Config, agent: &Agent) -> bool {
    !agent.sessions.is_empty() && cfg.source_on(&agent.name)
}

pub fn git_root(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// Count nested Markdown blockquotes, with or without spaces between the marks.
fn blockquote(mut line: &str) -> (usize, &str) {
    let mut depth = 0;
    while let Some(rest) = line.strip_prefix('>') {
        depth += 1;
        line = rest.trim_start();
    }
    (depth, line)
}

fn code_fence(line: &str) -> Option<(&str, &str)> {
    let marker = *line.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let width = line.bytes().take_while(|&byte| byte == marker).count();
    let info = &line[width..];
    (width >= 3 && (marker != b'`' || !info.contains('`'))).then_some((&line[..width], info))
}

fn heading_level_and_text(line: &str) -> Option<(u8, String)> {
    let marks = line.bytes().take_while(|&b| b == b'#').count();
    let rest = &line[marks..];
    if !(1..=6).contains(&marks) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    // Markdown allows an optional closing run of `#` marks, preceded by a space or tab:
    // `## Ideas ##` is the heading `Ideas`, but the `#` in `## Learn C#` is part of a word.
    let text = rest.trim_end();
    let closing = text.bytes().rev().take_while(|&b| b == b'#').count();
    let before = &text[..text.len() - closing];
    let title = if closing > 0 && before.ends_with([' ', '\t']) {
        plain_heading(before.trim())
    } else {
        plain_heading(text.trim())
    };
    Some((marks as u8, title))
}

/// The text of a Markdown heading: 1 to 6 `#` marks, then a space or the end of the line.
/// `#work` or `#project/sleepytoken` is an Obsidian or Logseq tag, not a heading. The name is
/// what a reader sees: see [`plain_heading`].
fn heading_text(line: &str) -> Option<String> {
    heading_level_and_text(line).map(|(_, text)| text)
}

/// A heading as it reads: without the `**`, `__`, `*` or `_` around its words, and with a wiki
/// link as the name Obsidian shows (`[[Page|Alias]]` is `Alias`). A `_` or `*` inside a word,
/// like `snake_case`, or standing alone, like `a * b`, stays.
fn plain_heading(text: &str) -> String {
    let mut linked = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("[[") {
        let after = &rest[open + 2..];
        let Some(close) = after.find("]]") else { break };
        let target = &after[..close];
        linked.push_str(&rest[..open]);
        linked.push_str(target.rsplit_once('|').map_or(target, |(_, alias)| alias));
        rest = &after[close + 2..];
    }
    linked.push_str(rest);

    let chars: Vec<char> = linked.chars().collect();
    let mut out = String::with_capacity(linked.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '*' && c != '_' {
            out.push(c);
            i += 1;
            continue;
        }
        let end = i + chars[i..].iter().take_while(|&&m| m == c).count();
        let before = i.checked_sub(1).map(|b| chars[b]);
        let after = chars.get(end).copied();
        let word = |ch: Option<char>| ch.is_some_and(char::is_alphanumeric);
        let space = |ch: Option<char>| ch.is_none_or(char::is_whitespace);
        // A mark opens emphasis before a word or closes it after one; inside a word, or
        // between spaces, it is text.
        let opens = !word(before) && !space(after);
        let closes = !space(before) && !word(after);
        if !(opens || closes) {
            out.extend(&chars[i..end]);
        }
        i = end;
    }
    out
}

/// What follows a Markdown list marker (`-`, `*`, `+`, `1.` or `1)`) and its space, or None when
/// the line is not a list item.
fn after_list_marker(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let rest = match digits {
        0 => line.strip_prefix(['-', '*', '+'])?,
        1..=9 => line[digits..].strip_prefix(['.', ')'])?,
        _ => return None,
    };
    rest.starts_with([' ', '\t']).then(|| rest.trim_start())
}

/// A list item's text without a one-character status box in front, like Obsidian's `[/]`, `[>]`
/// or `[!]`. A link or note in brackets, like `[[Page]]` or `[draft]`, stays.
fn without_status_box(item: &str) -> &str {
    let mut chars = item.chars();
    match (chars.next(), chars.next(), chars.next(), chars.next()) {
        (Some('['), Some(c), Some(']'), Some(' ' | '\t')) if !c.is_whitespace() && c != '[' => {
            chars.as_str().trim_start()
        }
        _ => item,
    }
}

/// The first comment opener in `rest` that is not inside inline code, as its byte offset, the
/// opener and its closing mark. A code span opens with a run of backticks and closes with a run
/// of the same length on the same line; an unmatched run is literal text, so a comment after it
/// still opens. In Obsidian, `` `%%` `` is shown as code, not read as a comment (#309).
fn comment_opener(rest: &str) -> Option<(usize, &'static str, &'static str)> {
    let bytes = rest.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        // An escaped backtick opens no code span, and an escaped backslash escapes nothing:
        // only an odd number of backslashes before a backtick leaves it escaped.
        if bytes[at] == b'\\' && matches!(bytes.get(at + 1), Some(b'`' | b'\\')) {
            at += 2;
            continue;
        }
        if bytes[at] == b'`' {
            let width = bytes[at..].iter().take_while(|&&b| b == b'`').count();
            let mut scan = at + width;
            let mut closed = None;
            while scan < bytes.len() {
                if bytes[scan] == b'`' {
                    let run = bytes[scan..].iter().take_while(|&&b| b == b'`').count();
                    if run == width {
                        closed = Some(scan + run);
                        break;
                    }
                    scan += run;
                } else {
                    scan += rest[scan..].chars().next().map_or(1, char::len_utf8);
                }
            }
            at = closed.unwrap_or(at + width);
            continue;
        }
        for (start, close) in [("%%", "%%"), ("<!--", "-->")] {
            if rest[at..].starts_with(start) {
                return Some((at, start, close));
            }
        }
        at += rest[at..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// The text of `line` outside comments, and the comment still open at its end: Obsidian's
/// `%% ... %%` and HTML's `<!-- ... -->`, which may span lines. `open` is the closing mark of a
/// comment left open by an earlier line. Nothing in a comment is shown in the note, so nothing in
/// it is an idea. An opener inside inline code opens no comment.
fn outside_comments(line: &str, mut open: Option<&'static str>) -> (String, Option<&'static str>) {
    let mut out = String::new();
    let mut rest = line;
    loop {
        if let Some(close) = open {
            let Some(end) = rest.find(close) else {
                return (out, open);
            };
            rest = &rest[end + close.len()..];
            open = None;
            continue;
        }
        let Some((at, start, close)) = comment_opener(rest) else {
            out.push_str(rest);
            return (out, None);
        };
        out.push_str(&rest[..at]);
        rest = &rest[at + start.len()..];
        open = Some(close);
    }
}

/// A Markdown thematic break: three or more `-`, `*` or `_` of one kind, with
/// optional spaces between them (`---`, `***`, `* * *`).
fn thematic_break(line: &str) -> bool {
    let mut marks = line.chars().filter(|c| !matches!(c, ' ' | '\t'));
    let Some(first) = marks.next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && marks.clone().count() >= 2 && marks.all(|c| c == first)
}

/// What follows a Logseq task marker from `markers` (`TODO Write the post`): the marker in
/// capitals, as Logseq writes it, then a space.
fn logseq_marker<'a>(rest: &'a str, markers: &[&str]) -> Option<&'a str> {
    markers.iter().find_map(|m| {
        rest.strip_prefix(m)
            .filter(|after| after.starts_with([' ', '\t']))
    })
}

/// The text of an open Logseq task: a block that starts with `TODO`, `DOING`, `LATER`, `NOW`,
/// `WAITING`, `WAIT`, `STARTED` or `IN-PROGRESS`, the markers Logseq gives a task until it is
/// `DONE` or `CANCELED`.
fn logseq_open_task(rest: &str) -> Option<&str> {
    logseq_marker(
        rest,
        &[
            "TODO",
            "DOING",
            "LATER",
            "NOW",
            "WAITING",
            "WAIT",
            "STARTED",
            "IN-PROGRESS",
        ],
    )
    .map(without_priority)
}

/// `task` without a Logseq priority like `[#A]` right at its start. Logseq writes it after the
/// marker (`TODO [#A] Write the post`); it is metadata, not part of the idea.
fn without_priority(task: &str) -> &str {
    let task = task.trim_start();
    let mut chars = task.chars();
    if chars.next() == Some('[')
        && chars.next() == Some('#')
        && chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.next() == Some(']')
    {
        let after = chars.as_str();
        if after.is_empty() || after.starts_with([' ', '\t']) {
            return after.trim_start();
        }
    }
    task
}

/// `text` without the signs of an Obsidian Tasks task: `📅` due, `⏳` scheduled, `🛫`
/// start and `➕` created, each with a `YYYY-MM-DD` date; `🔺 ⏫ 🔼 🔽 ⏬` for priority;
/// `🆔` and `⛔` with the task ids they name; `🏁 keep` / `🏁 delete` for what to do
/// once the task is done; and `🔁` with a recognisable recurrence rule after it (`every week
/// on Friday`, `every month when done`, `every Monday`). They are metadata the plugin keeps at the end of the line, not
/// part of the idea, and they change each time the task is rescheduled. Any other emoji,
/// a sign with no value after it, a `🔁` with no recognisable rule after it (as in `Add a 🔁
/// repeat button`), a tag or text after a rule, and brackets that are not a Dataview field stay. The
/// same fields in Dataview format, as `[due:: 2026-12-18]` or `(repeat:: every day)`, go too.
fn without_task_signs(text: &str) -> Cow<'_, str> {
    const DATE_SIGNS: [char; 4] = ['📅', '⏳', '🛫', '➕'];
    const PRIORITY_SIGNS: [char; 5] = ['🔺', '⏫', '🔼', '🔽', '⏬'];
    const ID_SIGNS: [char; 2] = ['🆔', '⛔'];
    const DONE_SIGN: char = '🏁';
    const RECURRENCE_SIGN: char = '🔁';
    // Emoji may carry a variation selector right after them.
    fn after_sign(rest: &str) -> &str {
        rest.strip_prefix('\u{fe0f}').unwrap_or(rest)
    }
    fn date_len(rest: &str) -> Option<usize> {
        let date = rest.get(..10)?;
        let shaped = date.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
        (shaped && !rest[10..].starts_with(|c: char| c.is_ascii_digit())).then_some(10)
    }
    /// The end of the recurrence rule at the start of `rest` (the text after `🔁`), or `None`
    /// when what follows is not a rule. A rule is `every`, an optional count, a unit (`day`,
    /// `weeks`, `weekday`, a weekday or month name, …), an optional `on …` clause (weekdays, `the last Friday`,
    /// `January 15th`, …) and an optional `when done`. Only those words are consumed, so the
    /// rule stops before any other sign, tag or text, which stays.
    fn recurrence_end(rest: &str) -> Option<usize> {
        // The next word at or after `pos`, as its byte range. Words are ASCII letters and
        // digits separated by spaces or tabs; anything else (an emoji, `#`, …) ends the rule.
        fn next_word(rest: &str, pos: usize) -> Option<(usize, usize)> {
            let bytes = rest.as_bytes();
            let mut start = pos;
            while start < bytes.len() && matches!(bytes[start], b' ' | b'\t') {
                start += 1;
            }
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                end += 1;
            }
            (end > start).then_some((start, end))
        }
        fn is(rest: &str, word: (usize, usize), options: &[&str]) -> bool {
            options
                .iter()
                .any(|option| rest[word.0..word.1].eq_ignore_ascii_case(option))
        }
        const WEEKDAYS: [&str; 17] = [
            "monday",
            "tuesday",
            "wednesday",
            "thursday",
            "friday",
            "saturday",
            "sunday",
            "mon",
            "tue",
            "tues",
            "wed",
            "thu",
            "thur",
            "thurs",
            "fri",
            "sat",
            "sun",
        ];
        const MONTHS: [&str; 24] = [
            "january",
            "february",
            "march",
            "april",
            "may",
            "june",
            "july",
            "august",
            "september",
            "october",
            "november",
            "december",
            "jan",
            "feb",
            "mar",
            "apr",
            "jun",
            "jul",
            "aug",
            "sep",
            "sept",
            "oct",
            "nov",
            "dec",
        ];
        // `15`, `15th`, `first`, `last`, … as in `on the 15th` or `on January 15th`.
        fn ordinal(rest: &str, word: (usize, usize)) -> bool {
            if is(
                rest,
                word,
                &["first", "second", "third", "fourth", "fifth", "last"],
            ) {
                return true;
            }
            let text = &rest[word.0..word.1];
            let digits = text
                .strip_suffix(|c: char| c.is_ascii_alphabetic())
                .and_then(|head| head.strip_suffix(|c: char| c.is_ascii_alphabetic()))
                .unwrap_or(text);
            !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && (digits.len() == text.len()
                    || ["st", "nd", "rd", "th"]
                        .iter()
                        .any(|suffix| text[digits.len()..].eq_ignore_ascii_case(suffix)))
        }
        let mut word = next_word(rest, 0)?;
        if !is(rest, word, &["every"]) {
            return None;
        }
        word = next_word(rest, word.1)?;
        // An optional count: `every 2 weeks`, `every other week`.
        if rest[word.0..word.1].bytes().all(|b| b.is_ascii_digit()) || is(rest, word, &["other"]) {
            word = next_word(rest, word.1)?;
        }
        // A weekday or month name is a unit too: `every Monday`, `every January`.
        let named_unit = is(rest, word, &WEEKDAYS) || is(rest, word, &MONTHS);
        if !named_unit
            && !is(
                rest,
                word,
                &[
                    "day", "days", "week", "weeks", "month", "months", "year", "years", "weekday",
                    "weekdays", "weekend", "weekends",
                ],
            )
        {
            return None;
        }
        let mut end = word.1;
        // `every January 15th`: the day belongs to the rule, as in `on January 15th`.
        if is(rest, word, &MONTHS)
            && let Some(day) = next_word(rest, end).filter(|day| ordinal(rest, *day))
        {
            end = day.1;
        }
        // An optional `on …` clause, consumed only when it parses as one.
        if let Some(on) = next_word(rest, end).filter(|word| is(rest, *word, &["on"]))
            && let Some(first) = next_word(rest, on.1)
        {
            let clause_end = if is(rest, first, &WEEKDAYS) {
                // A weekday list: `on Monday, Wednesday`, `on Monday and Wednesday`.
                let mut list_end = first.1;
                loop {
                    let after_comma = if rest[list_end..].starts_with(',') {
                        next_word(rest, list_end + 1)
                    } else {
                        None
                    };
                    let after_and = next_word(rest, list_end)
                        .filter(|word| is(rest, *word, &["and"]))
                        .and_then(|and| next_word(rest, and.1));
                    match after_comma.or(after_and) {
                        Some(day) if is(rest, day, &WEEKDAYS) => list_end = day.1,
                        _ => break,
                    }
                }
                Some(list_end)
            } else if is(rest, first, &["the"]) {
                // `on the 15th`, `on the last Friday`, `on the 15th of January`.
                next_word(rest, first.1)
                    .filter(|word| ordinal(rest, *word))
                    .map(|nth| {
                        let mut clause_end = nth.1;
                        if let Some(day) = next_word(rest, clause_end)
                            .filter(|word| is(rest, *word, &WEEKDAYS) || is(rest, *word, &["day"]))
                        {
                            clause_end = day.1;
                        }
                        if let Some(month) = next_word(rest, clause_end)
                            .filter(|word| is(rest, *word, &["of"]))
                            .and_then(|of| next_word(rest, of.1))
                            .filter(|word| is(rest, *word, &MONTHS) || is(rest, *word, &["the"]))
                        {
                            clause_end = month.1;
                            if is(rest, month, &["the"])
                                && let Some(name) = next_word(rest, clause_end).filter(|word| {
                                    is(rest, *word, &MONTHS) || is(rest, *word, &["month"])
                                })
                            {
                                clause_end = name.1;
                            }
                        }
                        clause_end
                    })
            } else if is(rest, first, &MONTHS) {
                // `on January 15th`.
                next_word(rest, first.1)
                    .filter(|word| ordinal(rest, *word))
                    .map(|day| day.1)
            } else if ordinal(rest, first) {
                Some(first.1)
            } else {
                None
            };
            if let Some(clause_end) = clause_end {
                end = clause_end;
            }
        }
        // An optional `when done` suffix.
        if let Some(done) = next_word(rest, end)
            .filter(|word| is(rest, *word, &["when"]))
            .and_then(|when| next_word(rest, when.1))
            .filter(|word| is(rest, *word, &["done"]))
        {
            end = done.1;
        }
        Some(end)
    }
    // An Obsidian Reminder plugin timestamp `(@2026-12-18)` or `(@2026-12-18 10:00)`.
    fn reminder_len(rest: &str) -> Option<usize> {
        let after_at = rest.strip_prefix("(@")?;
        let d_len = date_len(after_at)?;
        let mut pos = 2 + d_len;
        let after_date = &rest[pos..];
        let trimmed = after_date.trim_start_matches([' ', '\t']);
        if trimmed.len() < after_date.len()
            && let Some(time) = trimmed.get(..5)
        {
            let tb = time.as_bytes();
            if tb[0].is_ascii_digit()
                && tb[1].is_ascii_digit()
                && tb[2] == b':'
                && tb[3].is_ascii_digit()
                && tb[4].is_ascii_digit()
                && !trimmed[5..].starts_with(|c: char| c.is_ascii_digit())
            {
                pos += (after_date.len() - trimmed.len()) + 5;
            }
        }
        rest[pos..].starts_with(')').then_some(pos + 1)
    }
    // A Dataview inline field, `[due:: 2026-12-18]` or `(repeat:: every day)`: a name of
    // letters, digits, `-` or `_`, then `::`, a space and a value up to the closing
    // bracket. `[draft]`, `[[Page]]` and `(see the Foo::bar docs)` are not fields.
    fn dataview_field_len(rest: &str) -> Option<usize> {
        let (open, close) = match rest.chars().next()? {
            '[' => ('[', ']'),
            '(' => ('(', ')'),
            _ => return None,
        };
        let inner = &rest[open.len_utf8()..];
        let name_len = inner
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            .count();
        if name_len == 0 {
            return None;
        }
        let after_name = inner[name_len..].strip_prefix("::")?;
        let value = after_name.strip_prefix([' ', '\t'])?;
        // The value may hold nested brackets of the same kind, like a link:
        // `[project:: [[Blog]]]` ends at the last `]`, not the first.
        let mut depth = 1usize;
        let mut end = None;
        for (i, ch) in value.char_indices() {
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
        }
        let end = end?;
        if value[..end].trim().is_empty() {
            return None;
        }
        Some(
            open.len_utf8()
                + name_len
                + 2
                + (after_name.len() - value.len())
                + end
                + close.len_utf8(),
        )
    }
    fn id_list_len(rest: &str) -> Option<usize> {
        fn id_len(id: &str) -> usize {
            id.bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
                .count()
        }
        let mut len = id_len(rest);
        if len == 0 {
            return None;
        }
        let mut rest = &rest[len..];
        // Obsidian Tasks allows spaces around the commas: `⛔ beta1, blog2`.
        while let Some(next) = rest
            .trim_start_matches([' ', '\t'])
            .strip_prefix(',')
            .map(|next| next.trim_start_matches([' ', '\t']))
            .filter(|next| id_len(next) > 0)
        {
            len += rest.len() - next.len() + id_len(next);
            rest = &next[id_len(next)..];
        }
        Some(len)
    }
    fn done_action_len(rest: &str) -> Option<usize> {
        ["keep", "delete"].iter().find_map(|word| {
            rest.strip_prefix(word)
                .filter(|after| {
                    !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                })
                .map(|_| word.len())
        })
    }
    if !text.contains(|c| {
        DATE_SIGNS.contains(&c)
            || PRIORITY_SIGNS.contains(&c)
            || ID_SIGNS.contains(&c)
            || c == DONE_SIGN
            || c == '['
            || c == '('
            || c == RECURRENCE_SIGN
    }) {
        return Cow::Borrowed(text);
    }
    let mut kept = String::with_capacity(text.len());
    let mut changed = false;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        // A field-shaped example inside a code span is content, not metadata:
        // "Document `[due:: tomorrow]` syntax" keeps its example.
        if c == '`' {
            let ticks = rest.bytes().take_while(|b| *b == b'`').count();
            let body = &rest[ticks..];
            let mut scan = body;
            let mut span_len = None;
            while let Some(i) = scan.find('`') {
                let run = scan[i..].bytes().take_while(|b| *b == b'`').count();
                if run == ticks {
                    span_len = Some(ticks + (body.len() - scan.len()) + i + run);
                    break;
                }
                scan = &scan[i + run..];
            }
            if let Some(n) = span_len {
                kept.push_str(&rest[..n]);
                rest = &rest[n..];
            } else {
                kept.push_str(&rest[..ticks]);
                rest = &rest[ticks..];
            }
            continue;
        }
        let dropped = if PRIORITY_SIGNS.contains(&c) {
            Some(after_sign(after))
        } else if c == RECURRENCE_SIGN {
            // Only a recognisable rule goes; a `🔁` in prose, and whatever follows a rule,
            // stay.
            let rule = after_sign(after);
            recurrence_end(rule).map(|end| &rule[end..])
        } else if DATE_SIGNS.contains(&c) {
            let spaced = after_sign(after).trim_start_matches([' ', '\t']);
            date_len(spaced).map(|n| &spaced[n..])
        } else if ID_SIGNS.contains(&c) {
            let spaced = after_sign(after).trim_start_matches([' ', '\t']);
            id_list_len(spaced).map(|n| &spaced[n..])
        } else if c == DONE_SIGN {
            let spaced = after_sign(after).trim_start_matches([' ', '\t']);
            done_action_len(spaced).map(|n| &spaced[n..])
        } else if c == '[' {
            dataview_field_len(rest).map(|n| &rest[n..])
        } else if c == '(' {
            reminder_len(rest)
                .or_else(|| dataview_field_len(rest))
                .map(|n| &rest[n..])
        } else {
            None
        };
        match dropped {
            Some(next) => {
                changed = true;
                rest = next;
            }
            None => {
                kept.push(c);
                rest = after;
            }
        }
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    Cow::Owned(kept.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// True when `line` is a Markdown link reference definition (`[label]: https://...`),
/// a footnote definition (`[^id]: ...`), a standalone image/embed (`![[...]]` or `![alt](url)`),
/// or a standalone HTML tag (`<details>`, `</details>`, `<summary>...</summary>`, `<br>`).
fn non_continuation_line(line: &str) -> bool {
    static LINK_REF: OnceLock<Option<Regex>> = OnceLock::new();
    static FOOTNOTE_DEF: OnceLock<Option<Regex>> = OnceLock::new();
    static STANDALONE_IMG: OnceLock<Option<Regex>> = OnceLock::new();
    static STANDALONE_HTML: OnceLock<Option<Regex>> = OnceLock::new();
    if line.starts_with('[') {
        if FOOTNOTE_DEF
            .get_or_init(|| Regex::new(r"^\[\^[A-Za-z0-9_-]+\]:").ok())
            .as_ref()
            .is_some_and(|re| re.is_match(line))
        {
            return true;
        }
        if LINK_REF
            .get_or_init(|| Regex::new(r"^\[[^\]]+\]:[ \t]+\S").ok())
            .as_ref()
            .is_some_and(|re| re.is_match(line))
        {
            return true;
        }
    }
    if line.starts_with("![")
        && STANDALONE_IMG
            .get_or_init(|| Regex::new(r"^(?:!\[\[[^\]]+\]\]|!\[[^\]]*\]\([^)]*\))$").ok())
            .as_ref()
            .is_some_and(|re| re.is_match(line))
    {
        return true;
    }
    if line.starts_with('<')
        && STANDALONE_HTML
            .get_or_init(|| {
                Regex::new(
                    r"(?i)^<(?:[a-z][a-z0-9-]*(?:\s+[^>]*)?/?|/[a-z][a-z0-9-]*|summary(?:\s+[^>]*)?>[^<]*</summary)>$",
                )
                .ok()
            })
            .as_ref()
            .is_some_and(|re| re.is_match(line))
    {
        return true;
    }
    false
}

/// Remove inline Markdown footnote references like `[^crdt]` or `[^1]` (and leading spaces).
fn without_footnotes(text: &str) -> Cow<'_, str> {
    static FOOTNOTE_REF: OnceLock<Option<Regex>> = OnceLock::new();
    if !text.contains("[^") {
        return Cow::Borrowed(text);
    }
    FOOTNOTE_REF
        .get_or_init(|| Regex::new(r"[ \t]*\[\^[A-Za-z0-9_-]+\]").ok())
        .as_ref()
        .map_or(Cow::Borrowed(text), |re| re.replace_all(text, ""))
}

/// A Logseq block property line, like `id:: 6571a2b3-...` or `collapsed:: true`: a name of
/// letters, digits, `-` or `_`, then `::` and a space or the end of the line. Logseq keeps these
/// under the block, and they are not part of the task. `see the Foo::bar docs` is not one.
fn logseq_property(line: &str) -> bool {
    let Some((name, after)) = line.split_once("::") else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && (after.is_empty() || after.starts_with([' ', '\t']))
}

/// A line Logseq adds under a block that is not part of the task: a planning line (`SCHEDULED:
/// <2026-12-14 Mon>`, `DEADLINE: <...>`) or a drawer line (`:LOGBOOK:`, `:PROPERTIES:`, `:END:`).
/// The `CLOCK:` lines inside a drawer are never reached, since the drawer line comes first.
fn logseq_planning(line: &str) -> bool {
    if line.starts_with("SCHEDULED:") || line.starts_with("DEADLINE:") {
        return true;
    }
    line.strip_prefix(':')
        .and_then(|rest| rest.strip_suffix(':'))
        .is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// A Logseq Org block marker line, like `#+BEGIN_COMMENT` or `#+end_src`: whether it opens
/// (`true`) or closes (`false`) a block, and the block name in capitals. Anything after the
/// name, like the language in `#+BEGIN_SRC rust`, is not part of it.
fn org_block_marker(line: &str) -> Option<(bool, String)> {
    let rest = line.strip_prefix("#+")?;
    let (opens, rest) = if rest
        .get(..6)
        .is_some_and(|s| s.eq_ignore_ascii_case("BEGIN_"))
    {
        (true, &rest[6..])
    } else if rest
        .get(..4)
        .is_some_and(|s| s.eq_ignore_ascii_case("END_"))
    {
        (false, &rest[4..])
    } else {
        return None;
    };
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    let after = &rest[name.len()..];
    (!name.is_empty() && (after.is_empty() || after.starts_with([' ', '\t'])))
        .then(|| (opens, name.to_ascii_uppercase()))
}

/// Org blocks whose contents are not note text, as in a code fence: a comment, an example,
/// source code, a query or an export. Other blocks, like `QUOTE`, hold text that is read.
fn org_block_is_skipped(name: &str) -> bool {
    matches!(name, "COMMENT" | "EXAMPLE" | "SRC" | "QUERY" | "EXPORT")
}

/// `text` without an Obsidian block ID at its very end: a space, `^`, then
/// letters, digits and `-`, as in `Write the release notes ^release-notes`.
/// Obsidian hides the ID when the note is shown, so it is not part of the
/// idea. A `^` elsewhere, as in `2^10` or `^ see above`, stays.
fn without_block_id(text: &str) -> &str {
    let Some((before, id)) = text.rsplit_once(" ^") else {
        return text;
    };
    if !before.is_empty()
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        before.trim_end()
    } else {
        text
    }
}

pub fn lines_with_ideas(
    body: &str,
    source: &str,
    location: &str,
    when: DateTime<Local>,
    repo: Option<PathBuf>,
) -> Vec<Item> {
    ideas_in_lines(body, source, location, when, repo, true, true)
}

/// Like [`lines_with_ideas`] for Bear notes, where a trailing `^ERROR` is
/// literal text, not an Obsidian block ID, so it stays.
pub fn bear_lines_with_ideas(
    body: &str,
    source: &str,
    location: &str,
    when: DateTime<Local>,
    repo: Option<PathBuf>,
) -> Vec<Item> {
    ideas_in_lines(body, source, location, when, repo, false, false)
}

/// Like [`lines_with_ideas`] for plain text, such as Apple Notes, where
/// `%%` and `<!--` are literal text and not comments.
pub fn plain_lines_with_ideas(
    body: &str,
    source: &str,
    location: &str,
    when: DateTime<Local>,
    repo: Option<PathBuf>,
) -> Vec<Item> {
    ideas_in_lines(body, source, location, when, repo, false, false)
}

/// Whether a quoted line opens an Obsidian `[!todo]` callout: any case, and folded `-` or `+`.
fn is_todo_callout(line: &str) -> bool {
    line.strip_prefix("[!")
        .and_then(|rest| rest.split_once(']'))
        .is_some_and(|(kind, _)| {
            kind.strip_suffix(['-', '+'])
                .unwrap_or(kind)
                .eq_ignore_ascii_case("todo")
        })
}

fn ideas_in_lines(
    body: &str,
    source: &str,
    location: &str,
    when: DateTime<Local>,
    repo: Option<PathBuf>,
    comments: bool,
    block_ids: bool,
) -> Vec<Item> {
    let mut out = Vec::new();
    // Some Windows editors put a byte order mark in front of the file.
    let body = body.strip_prefix('\u{feff}').unwrap_or(body);
    let lines: Vec<&str> = body.lines().collect();
    let mut headings: Vec<(u8, String)> = Vec::new();
    let set_heading = |headings: &mut Vec<(u8, String)>, level: u8, title: String| {
        headings.retain(|(l, _)| *l < level);
        headings.push((level, title));
    };
    let mut open_fence: Option<(usize, String)> = None;
    let mut open_org_block: Option<(usize, String)> = None;
    let mut open_comment = None;
    let mut skip_next = false;
    // The depth of the Obsidian `[!todo]` callout the line is in: its plain list items are ideas.
    let mut todo_callout: Option<usize> = None;
    let mut front_matter = lines.first().is_some_and(|l| l.trim() == "---")
        && lines.iter().skip(1).any(|l| l.trim() == "---");
    for (i, raw) in lines.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        // Front matter and fences are read from the raw line, so a `%%` or
        // `<!--` in a YAML value or a fence's info string opens no comment.
        if front_matter {
            if i > 0 && raw.trim() == "---" {
                front_matter = false;
            }
            continue;
        }
        let (depth, quoted) = blockquote(raw.trim());
        // A callout ends at the first line that is not quoted.
        if depth == 0 {
            todo_callout = None;
        }
        let fence = code_fence(quoted);
        // A quoted fence ends with its quote. Deeper quote marks inside it are literal.
        if let Some((open_depth, open)) = &open_fence
            && depth >= *open_depth
        {
            if depth == *open_depth
                && let Some((marker, "")) = fence
                && marker.starts_with(open.as_str())
            {
                open_fence = None;
            }
            continue;
        }
        open_fence = None;
        // A quoted Org block ends with its quote, like a quoted fence. Inside a skipped
        // block nothing is read and no heading is set, as in a code fence; only the
        // matching `#+END_` line closes it.
        if let Some((open_depth, open)) = &open_org_block
            && depth >= *open_depth
        {
            if depth == *open_depth
                && let Some((false, name)) = org_block_marker(quoted)
                && name == *open
            {
                open_org_block = None;
            }
            continue;
        }
        open_org_block = None;
        if open_comment.is_none()
            && let Some((opens, name)) = org_block_marker(quoted)
        {
            if opens && org_block_is_skipped(&name) {
                open_org_block = Some((depth, name));
            }
            // A marker line itself is never an idea, whatever block it names.
            continue;
        }
        if open_comment.is_none()
            && let Some((marker, _)) = fence
        {
            open_fence = Some((depth, marker.to_string()));
            continue;
        }
        let visible;
        let line = if comments
            && (open_comment.is_some() || quoted.contains("%%") || quoted.contains("<!--"))
        {
            (visible, open_comment) = outside_comments(quoted, open_comment);
            visible.trim()
        } else {
            quoted
        };
        if let Some((marker, _)) = code_fence(line) {
            open_fence = Some((depth, marker.to_string()));
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if depth > 0 && line.starts_with("[!") {
            todo_callout = is_todo_callout(line).then_some(depth);
        }
        // A heading inside a quote must not change the surrounding note's heading.
        let heading_hit = if depth == 0 {
            if let Some((level, h)) = heading_level_and_text(line) {
                Some((level, h, false))
            } else if let Some((level, h)) =
                after_list_marker(line).and_then(heading_level_and_text)
            {
                // In Logseq every line is a block, so a heading is a list item: `- ## Ideas`,
                // with its children indented under it. A tag like `- #work` is not a heading.
                Some((level, h, false))
            } else if after_list_marker(line).is_none()
                && let Some(next) = lines.get(i + 1)
                && {
                    let next = next.trim();
                    !next.is_empty()
                        && (next.chars().all(|c| c == '=') || next.chars().all(|c| c == '-'))
                }
            {
                let level = if lines[i + 1].trim().starts_with('=') {
                    1
                } else {
                    2
                };
                skip_next = true;
                Some((level, plain_heading(line), true))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((level, h, is_setext)) = heading_hit {
            let parent = headings
                .last()
                .map(|(_, t)| t.as_str())
                .unwrap_or("")
                .to_string();
            let as_idea = ideas::starts_like_idea(&h).then(|| h.clone());
            set_heading(&mut headings, level, h);
            if let Some(idea) = as_idea {
                let mut text = String::new();
                if !parent.is_empty() {
                    text.push_str(&format!("(under \"{parent}\") "));
                }
                let start = text.len();
                text.push_str(&idea);
                let skip = if is_setext { i + 2 } else { i + 1 };
                let continues = if open_comment.is_some() { 0 } else { 2 };
                for next in lines.iter().skip(skip).take(continues) {
                    let (next_depth, next) = blockquote(next.trim());
                    if next_depth != depth
                        || next.is_empty()
                        || (depth > 0 && next.starts_with("[!"))
                        || (comments && comment_opener(next).is_some())
                        || heading_text(next).is_some()
                        || thematic_break(next)
                        || next.starts_with('|')
                        || non_continuation_line(next)
                        || after_list_marker(next).is_some()
                        || logseq_property(next)
                        || logseq_planning(next)
                        || org_block_marker(next).is_some()
                        || code_fence(next).is_some()
                        || ideas::starts_like_idea(next)
                    {
                        break;
                    }
                    text.push(' ');
                    text.push_str(next);
                }
                if block_ids {
                    let kept = start + without_block_id(&text[start..]).len();
                    text.truncate(kept);
                }
                out.push(Item {
                    source: source.to_string(),
                    location: format!("{location}:{}", i + 1),
                    text: crate::util::cut(&text, 500),
                    when,
                    repo: repo.clone(),
                    weight: 2.5,
                    ended_with: None,
                });
            }
            continue;
        }
        // `- - - -` or `* * * *` is a thematic break, not a list item: Markdown reads a line that
        // could be either as a break.
        let item = after_list_marker(line).filter(|_| !thematic_break(line));
        let unchecked = item.and_then(|rest| {
            // A short Logseq task is left to the line rules below, so it
            // still counts under a heading like `# TODO`, as before.
            rest.strip_prefix("[ ]")
                .or_else(|| rest.strip_prefix("[/]"))
                .map(|task| without_task_signs(task.trim()))
                .or_else(|| {
                    logseq_open_task(rest)
                        .map(|task| without_task_signs(task.trim()))
                        .filter(|task| task.len() >= 8)
                })
        });
        // `[-]` is a cancelled task (Obsidian): closed, like a checked box (#94). Logseq's `DONE`
        // and `CANCELED` blocks are closed the same way.
        let checked = item.is_some_and(|rest| {
            rest.starts_with("[x]")
                || rest.starts_with("[X]")
                || rest.starts_with("[-]")
                || logseq_marker(rest, &["DONE", "CANCELED", "CANCELLED"]).is_some()
        });
        // A list item struck through whole, `- ~~idea~~` or `- [ ] ~~task~~`, was crossed out:
        // dropped, like a checked box.
        let struck = item.is_some_and(|rest| {
            let text = rest
                .strip_prefix("[ ]")
                .or_else(|| rest.strip_prefix("[/]"))
                .unwrap_or(rest)
                .trim();
            let text = logseq_open_task(text).unwrap_or(text);
            text.len() > 4
                && text.starts_with("~~")
                && text.ends_with("~~")
                && !text[2..text.len() - 2].contains("~~")
        });
        if struck {
            continue;
        }
        let list_item = item.is_some() && !checked;
        let weight = match unchecked.as_deref() {
            Some(rest) if rest.len() >= 8 => 3.0,
            Some(_) => 0.0,
            None if ideas::starts_like_idea(line) => 2.5,
            None if list_item
                && (headings.iter().any(|(_, h)| ideas::idea_heading(h))
                    || todo_callout == Some(depth))
                && line.len() >= 12 =>
            {
                2.5
            }
            None => 0.0,
        };
        if weight < 1.0 {
            continue;
        }
        let mut text = String::new();
        if let Some((_, heading)) = headings.last()
            && !heading.is_empty()
        {
            text.push_str(&format!("(under \"{heading}\") "));
        }
        let start = text.len();
        // A short Logseq task that fell through to the line rules is cleaned like the others.
        let short_task = item.is_some_and(|rest| logseq_open_task(rest).is_some());
        match unchecked.as_deref() {
            Some(task) => text.push_str(task),
            None if short_task => text.push_str(&without_task_signs(line)),
            // A list item is its text, as a box is: not the `- ` before it, nor a status box of
            // Obsidian's other kinds, like `[/]` (in progress) or `[>]` (moved on).
            None => text.push_str(item.map_or(line, without_status_box)),
        }
        // A comment left open on this line hides the lines after it.
        let continues = if open_comment.is_some() { 0 } else { 2 };
        for next in lines.iter().skip(i + 1).take(continues) {
            let (next_depth, next) = blockquote(next.trim());
            if next_depth != depth
                || next.is_empty()
                || (depth > 0 && next.starts_with("[!"))
                || (comments && comment_opener(next).is_some())
                || heading_text(next).is_some()
                || thematic_break(next)
                || next.starts_with('|')
                || non_continuation_line(next)
                || after_list_marker(next).is_some()
                || logseq_property(next)
                || logseq_planning(next)
                || org_block_marker(next).is_some()
                || code_fence(next).is_some()
                || ideas::starts_like_idea(next)
            {
                break;
            }
            text.push(' ');
            if unchecked.is_some() {
                text.push_str(&without_task_signs(next));
            } else {
                text.push_str(next);
            }
        }
        if block_ids {
            let kept = start + without_block_id(&text[start..]).len();
            text.truncate(kept);
        }
        if let Cow::Owned(cleaned) = without_footnotes(&text[start..]) {
            text.truncate(start);
            text.push_str(cleaned.trim_end());
        }
        out.push(Item {
            source: source.to_string(),
            location: format!("{location}:{}", i + 1),
            text: crate::util::cut(&text, 500),
            when,
            repo: repo.clone(),
            weight,
            ended_with: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_unchecked_boxes_and_marker_lines() {
        let body = "# Plans\n- [ ] Write a Grok adapter for the night runner\n- [x] done thing that is long\nplain line we should do later in prose\nIdea: a menu bar app that shows tokens left\n```\n// TODO inside code is skipped\n```\n## Next steps\n- record the demo gif at night\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(items.len(), 3);
        assert!(items[2].text.contains("demo gif"));
        assert!(items[0].text.contains("Grok adapter"));
        assert!(items[0].text.contains("under \"Plans\""));
        assert_eq!(items[0].location, "notes.md:2");
        assert!(items[1].text.contains("menu bar"));

        // Obsidian Tasks dates and priorities are not part of the idea (#206). Other emoji stay.
        let body = "- [ ] Write the release notes for the beta 📅 2026-12-18 ⏫\n- [ ] Build a tiny menu bar token meter ➕ 2026-12-01 ⏳ 2026-12-20 🔽\n- [ ] 🔺 Ship the 🚀 launch post 🛫 2026-12-15\n- [ ] Plan the 📅 sprint review for next week\n- [ ] ⏫ 📅 2026-12-18\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Write the release notes for the beta",
                "Build a tiny menu bar token meter",
                "Ship the 🚀 launch post",
                "Plan the 📅 sprint review for next week",
            ]
        );

        // A byte order mark in front of the file does not hide the first line (#207).
        let body = "\u{feff}- [ ] Add a weekly digest of finished tasks\n- [ ] Build a tiny menu bar token meter\n";
        let items = lines_with_ideas(body, "markdown", "bom.md", Local::now(), None);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "Add a weekly digest of finished tasks");
        assert_eq!(items[0].location, "bom.md:1");
        assert_eq!(items[1].location, "bom.md:2");

        let body = "> [!todo] Later\n> - [ ] Add a weekly digest of finished tasks\n> Idea: a tiny menu bar token meter\n";
        let items = lines_with_ideas(body, "markdown", "callout.md", Local::now(), None);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "Add a weekly digest of finished tasks");

        // Bare labels are not ideas (#493).
        let bare = "# Kite project\nNext steps:\n- order the carbon rods for the frame\n\n**TODO:**\n1. write the setup guide\n";
        assert!(lines_with_ideas(bare, "markdown", "kite.md", Local::now(), None).is_empty());

        // Headings starting like an idea are read with their parent heading (#498).
        let headed = "# Week 50\n## Idea: a tiny menu bar app that shows the tokens left\nIt could live next to the clock.\n\n### TODO: move the blog to Zola before the new year\n";
        let headed_items = lines_with_ideas(headed, "markdown", "week.md", Local::now(), None);
        let headed_texts: Vec<_> = headed_items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            headed_texts,
            [
                "(under \"Week 50\") Idea: a tiny menu bar app that shows the tokens left It could live next to the clock.",
                "(under \"Idea: a tiny menu bar app that shows the tokens left\") TODO: move the blog to Zola before the new year",
            ]
        );
        assert_eq!(items[0].location, "callout.md:2");
        assert_eq!(items[1].text, "Idea: a tiny menu bar token meter");

        // Plain list items in a `[!todo]` callout read like items under an ideas heading, in any
        // case and folded or not. The note's heading is the same after the callout, and other
        // callouts are read as before.
        let body = "## Notes\n> [!todo] This week\n> - write the import script for old notes\n> - port my blog to a static site generator\n\n- a plain item outside of any callout\n";
        let items = lines_with_ideas(body, "markdown", "week.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Notes\") write the import script for old notes",
                "(under \"Notes\") port my blog to a static site generator",
            ]
        );
        for marker in ["[!TODO]", "[!Todo]-", "[!todo]+"] {
            let body = format!("> {marker} Later\n> - write the import script for old notes\n");
            let items = lines_with_ideas(&body, "markdown", "week.md", Local::now(), None);
            assert_eq!(items.len(), 1, "{marker}");
        }
        let body = "## Notes\n> [!todo]\n> - write the import script for old notes\n> ## Inside\n> - port my blog to a static site generator\n\n> [!note]\n> - write a changelog generator for my notes\n## Ideas\n> [!note]\n> - plain note item that should be read here\n";
        let items = lines_with_ideas(body, "markdown", "week.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Notes\") write the import script for old notes",
                "(under \"Notes\") port my blog to a static site generator",
                "(under \"Ideas\") plain note item that should be read here",
            ]
        );
        // The callout ends at the first line that is not quoted, and another callout ends it too.
        let body = "> [!todo]\n> - write the import script for old notes\nnot quoted\n> - quoted again but not in the callout\n> [!todo]\n> - port my blog to a static site generator\n> [!note]\n> - write a changelog generator for my notes\n";
        let items = lines_with_ideas(body, "markdown", "week.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "write the import script for old notes",
                "port my blog to a static site generator"
            ]
        );

        let body = "> >- [ ] Add a weekly digest\n>> of finished tasks\n> > - [x] Ship it already\n> > Idea: a tiny menu bar token meter\n>> [!note] Later\n";
        let items = lines_with_ideas(body, "markdown", "nested.md", Local::now(), None);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "Add a weekly digest of finished tasks");
        assert_eq!(items[1].text, "Idea: a tiny menu bar token meter");

        let body = "- [ ] Add a weekly digest of finished tasks\n+ [ ] Build a tiny menu bar token meter\n1. [ ] Write a changelog generator for my notes\n+ [x] Ship the release notes page\n2) [X] Record the demo video at night\n";
        let items = lines_with_ideas(body, "markdown", "todo.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Add a weekly digest of finished tasks",
                "Build a tiny menu bar token meter",
                "Write a changelog generator for my notes",
            ]
        );

        // An idea listed under an idea heading is its text: not the list marker before it, nor
        // a status box of Obsidian's other kinds. A link in brackets stays.
        let body = "## Ideas\n- a weather map for my running routes\n* [/] kite designer half done\n1. [>] boat tracker moved to next month\n- [[Garden]] planner for the spring beds\n";
        let items = lines_with_ideas(body, "markdown", "ideas.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Ideas\") a weather map for my running routes",
                "(under \"Ideas\") kite designer half done",
                "(under \"Ideas\") boat tracker moved to next month",
                "(under \"Ideas\") [[Garden]] planner for the spring beds",
            ]
        );

        // A list item struck through whole was crossed out, like a checked box. One with only
        // some words struck is still open.
        let body = "## Ideas\n- ~~a weather map for my running routes~~\n- [ ] ~~Build a tiny menu bar token meter~~\n* [ ] Write the ~~old~~ new release notes for the beta\n- [ ] ~~a~~ kite designer ~~b~~ for the beach\n- STARTED ~~Build a weekly digest of finished tasks~~\n- WAIT ~~Get the signed contract back~~\n- IN-PROGRESS ~~Add a weekly digest~~\n";
        let items = lines_with_ideas(body, "markdown", "ideas.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Ideas\") Write the ~~old~~ new release notes for the beta",
                "(under \"Ideas\") ~~a~~ kite designer ~~b~~ for the beach",
            ]
        );

        // A cancelled box, as Obsidian writes it, is closed like a checked one (#94).
        let body = "## Ideas\n- [ ] Add a weekly digest of finished tasks\n- [-] Port the whole app to Electron\n+ [-] Rewrite the notes parser in Go\n1. [-] Build a cloud sync service for notes\n";
        let items = lines_with_ideas(body, "markdown", "ideas.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            ["(under \"Ideas\") Add a weekly digest of finished tasks"]
        );

        // A thematic break right under a task ends the list; it is not glued onto the task (#204).
        let body = "- [ ] Write the release notes for the beta\n---\n- [ ] Build a tiny menu bar token meter\n***\n- [ ] Record the demo video at night\n* * *\n- [ ] Add a weekly digest of finished tasks\n___\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Write the release notes for the beta",
                "Build a tiny menu bar token meter",
                "Record the demo video at night",
                "Add a weekly digest of finished tasks",
            ]
        );

        // Obsidian in-progress `- [/]` is an open task (#490).
        let body = "# Week 50\n- [/] Write the importer for the old Evernote export\n- [ ] Add a weekly digest of finished tasks\n";
        let items = lines_with_ideas(body, "markdown", "week.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Week 50\") Write the importer for the old Evernote export",
                "(under \"Week 50\") Add a weekly digest of finished tasks",
            ]
        );

        // Link reference definitions, standalone images/embeds, standalone HTML tags, and
        // footnote definitions end a task; footnote references are stripped (#478, #479, #481, #482).
        let body = "- [ ] Write the release notes for the beta, see [the plan][plan]\n[plan]: https://example.com/beta-plan\n- [ ] Redraw the onboarding flow for the mobile app\n![[onboarding-sketch.png]]\n- [ ] Fix the cropped logo on the pricing page\n![logo](assets/logo-cropped.png)\n- [ ] Read the paper on CRDT text editing[^crdt]\n[^crdt]: Kleppmann et al, 2019.\n- [ ] Compare the two sync engines[^1] for the notes app\n";
        let items = lines_with_ideas(body, "markdown", "extra.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Write the release notes for the beta, see [the plan][plan]",
                "Redraw the onboarding flow for the mobile app",
                "Fix the cropped logo on the pricing page",
                "Read the paper on CRDT text editing",
                "Compare the two sync engines for the notes app",
            ]
        );

        let body = "## Ideas\n<details>\n<summary>Blog</summary>\n\n- port the old blog posts to the new theme\n</details>\n";
        let items = lines_with_ideas(body, "markdown", "later.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            ["(under \"Ideas\") port the old blog posts to the new theme"]
        );

        // A table row ends a task, but an inline pipe is part of the text (#480).
        let body = "- [ ] Compare the three hosting options for the blog\n| Host | Price |\n| Fly | 5 |\n- [ ] Document how to pipe commands\n  use a | b in the shell\n  | Command | Result |\n";
        let items = lines_with_ideas(body, "markdown", "hosting.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Compare the three hosting options for the blog",
                "Document how to pipe commands use a | b in the shell",
            ]
        );

        // An Obsidian block ID at the very end of the line is hidden in the
        // note, so it is not part of the idea (#205). A `^` elsewhere stays.
        let body = "- [ ] Write the release notes for the beta ^release-notes\nIdea: a tiny menu bar token meter ^token-meter\n- [ ] Check that 2^10 rows fit on the page\n- [ ] Look at the plan ^ see above\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Write the release notes for the beta",
                "Idea: a tiny menu bar token meter",
                "Check that 2^10 rows fit on the page",
                "Look at the plan ^ see above",
            ]
        );

        let body = "## Production backlog\n- [ ] Fix bug ^id\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(texts, ["(under \"Production backlog\") Fix bug"]);

        // A block ID at the end of a continuation line is dropped too, but
        // one in the middle of the block is literal text and stays.
        let body = "- [ ] Build a weekly digest\n  for the dashboard ^digest\n- [ ] Build a weekly digest\n  for the ^dashboard\n  and the team\n- [ ] Check the regex ^ERROR\n  before matching log lines\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Build a weekly digest for the dashboard",
                "Build a weekly digest for the ^dashboard and the team",
                "Check the regex ^ERROR before matching log lines",
            ]
        );

        assert_eq!(after_list_marker("12. next"), Some("next"));
        assert_eq!(after_list_marker("---"), None);
        assert_eq!(after_list_marker("2026.12 was a year"), None);
    }

    #[test]
    fn comments_hide_their_lines() {
        let body = "- [ ] Add a weekly digest of finished tasks\n%%\n- [ ] Port the whole app to Electron\nIdea: a cloud sync service\n%%\n<!--\n- [ ] Rewrite the notes parser in Go\n-->\n<!-- - [ ] An old task left in a one-line comment -->\n- [ ] Build a tiny menu bar token meter %% maybe as a widget %%\n- [ ] Record the demo video at night <!-- for the README\n- [ ] still in the comment -->\n```mermaid\n%% a mermaid comment, not an Obsidian one\n```\nIdea: a print layout for the report\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Add a weekly digest of finished tasks",
                "Build a tiny menu bar token meter",
                "Record the demo video at night",
                "Idea: a print layout for the report",
            ]
        );
        assert_eq!(items[3].location, "notes.md:16");

        // A `%%` or `<!--` inside inline code is shown as code, not read as a comment, so it
        // hides neither the rest of its line nor the lines after it (#309). A comment outside
        // the backticks on the same line is still hidden.
        let body = "- [ ] Explain the `%%` comment syntax in the guide\n- [ ] Write the release notes for the beta\n- [ ] Strip `<!--` comments from the export\n- [ ] Build a tiny menu bar token meter\n- [ ] Explain `%%` in the guide %% later %%\n- [ ] Document `` `%%` `` in the guide %% later %%\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Explain the `%%` comment syntax in the guide",
                "Write the release notes for the beta",
                "Strip `<!--` comments from the export",
                "Build a tiny menu bar token meter",
                "Explain `%%` in the guide",
                "Document `` `%%` `` in the guide",
            ]
        );

        // Two literal backslashes do not escape the backtick after them, so the code span
        // still opens and the balanced comment after it is removed, not left open over the
        // next task. The same holds for the HTML marker.
        let body = "- [ ] Keep \\\\`code` %% hidden `x` %% visible\n- [ ] Write the release notes for the beta\n- [ ] Keep \\\\`code` <!-- hidden `x` --> visible\n- [ ] Build a tiny menu bar token meter\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Keep \\\\`code` visible",
                "Write the release notes for the beta",
                "Keep \\\\`code` visible",
                "Build a tiny menu bar token meter",
            ]
        );

        // The same holds on a task's continuation line: a marker inside inline code there
        // does not drop the continuation, while a real comment still ends it.
        let body = "- [ ] Document the comment syntax in the guide\nExplain `%%` syntax in detail\n- [ ] Strip the HTML comments from the export\nExplain `<!--` syntax in detail\n- [ ] Write the release notes for the beta\n%% a real comment %%\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Document the comment syntax in the guide Explain `%%` syntax in detail",
                "Strip the HTML comments from the export Explain `<!--` syntax in detail",
                "Write the release notes for the beta",
            ]
        );
    }

    #[test]
    fn comment_markers_in_front_matter_fences_and_plain_text() {
        let texts =
            |items: Vec<Item>| -> Vec<String> { items.into_iter().map(|i| i.text).collect() };
        // A `<!--` in a YAML value does not hide the closing `---`.
        let body = "---\ntitle: \"HTML <!-- syntax\"\n---\n- [ ] Add export settings to the CLI\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(texts(items), ["Add export settings to the CLI"]);
        // A `%%` in a fence's info string does not outlive the fence.
        let body = "```mermaid %% label\ngraph TD\n```\nIdea: Add export settings\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(texts(items), ["Idea: Add export settings"]);
        // A comment left open does not run into the task as its continuation.
        let body = "- [ ] Write the specification <!-- hidden\nprivate continuation\n-->\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(texts(items), ["Write the specification"]);
        // Plain text (Apple Notes) has no comments.
        let body = "- [ ] Explain the <!-- opener in the guide\n- [ ] Add a 50%% discount banner\n";
        let items = plain_lines_with_ideas(body, "Apple Notes", "n", Local::now(), None);
        assert_eq!(
            texts(items),
            [
                "Explain the <!-- opener in the guide",
                "Add a 50%% discount banner"
            ]
        );
    }

    #[test]
    fn logseq_task_markers_are_open_and_closed_tasks() {
        let body = "- TODO Build a tool that renames screenshots by content\n- LATER Write a post about the night runner\n- NOW Record the demo video\n\t- DOING Port the parser to Rust\n- WAITING Hear back about the API access\n- WAIT Get the signed contract back from the client\n- STARTED Port the notes parser to Rust\n- IN-PROGRESS Add a weekly digest of finished tasks\n- DONE Ship the old landing page redesign\n- CANCELED Rewrite everything in Go\n- TODO: plain marker line stays an idea line\n- Todo list for the trip, written as prose\n- TODOS are not a marker here at all\n";
        let items = lines_with_ideas(
            body,
            "markdown",
            "journals/2026_12_13.md",
            Local::now(),
            None,
        );
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Build a tool that renames screenshots by content",
                "Write a post about the night runner",
                "Record the demo video",
                "Port the parser to Rust",
                "Hear back about the API access",
                "Get the signed contract back from the client",
                "Port the notes parser to Rust",
                "Add a weekly digest of finished tasks",
                "TODO: plain marker line stays an idea line",
            ]
        );
        assert_eq!(items[0].weight, 3.0);
        // A priority like `[#A]` after the marker is not part of the idea (#202). It does not
        // count towards the 8 characters a Logseq task needs, and `[#abc]` is not a priority.
        let body = "- TODO [#A] Add a weekly digest of finished tasks\n- LATER [#C] Build a tiny menu bar token meter\n- TODO [#B] Fix\n- DOING [#A]\n- NOW [#1] Record the demo video\n- TODO [#A]Write the post about the night runner\n";
        let items = lines_with_ideas(
            body,
            "markdown",
            "journals/2026_12_13.md",
            Local::now(),
            None,
        );
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Add a weekly digest of finished tasks",
                "Build a tiny menu bar token meter",
                "[#1] Record the demo video",
                "[#A]Write the post about the night runner",
            ]
        );
        // Block properties under a task are not part of it (#201), but a `::` later in a line is text.
        let body = "- TODO Build a tiny menu bar token meter\n  id:: 6571a2b3-1c2d-4e5f-8a9b-0c1d2e3f4a5b\n- LATER Write a post about the night runner\n  collapsed:: true\n  - first draft is in the drafts folder\n- NOW Port the notes parser to Rust\n  see the Foo::bar docs\n  collapsed::\n";
        let items = lines_with_ideas(
            body,
            "markdown",
            "journals/2026_12_13.md",
            Local::now(),
            None,
        );
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Build a tiny menu bar token meter",
                "Write a post about the night runner",
                "Port the notes parser to Rust see the Foo::bar docs",
            ]
        );
        // Planning and drawer lines under a task are not part of it (#200). A plain continuation
        // line, or one that only mentions a keyword, still is.
        let body = "- DOING Port the notes parser to Rust\n  :LOGBOOK:\n  CLOCK: [2026-12-13 Sun 10:02:11]\n  :END:\n- TODO Write the release notes for the beta\n  SCHEDULED: <2026-12-14 Mon>\n- LATER Add a weekly digest of finished tasks\n  DEADLINE: <2026-12-18 Fri>\n- NOW Record the demo video at night\n  with the new theme, scheduled: for Friday\n";
        let items = lines_with_ideas(
            body,
            "markdown",
            "journals/2026_12_13.md",
            Local::now(),
            None,
        );
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Port the notes parser to Rust",
                "Write the release notes for the beta",
                "Add a weekly digest of finished tasks",
                "Record the demo video at night with the new theme, scheduled: for Friday",
            ]
        );
        // Under an idea heading, a short task is listed as the line it was.
        let items = lines_with_ideas(
            "# TODO\n- TODO Fix bug\n",
            "markdown",
            "n.md",
            Local::now(),
            None,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "(under \"TODO\") - TODO Fix bug");
        // A short task with a date is judged on its cleaned text, so it falls back the same way.
        let items = lines_with_ideas(
            "# TODO\n- TODO Fix bug 📅 2026-12-18\n",
            "markdown",
            "n.md",
            Local::now(),
            None,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "(under \"TODO\") - TODO Fix bug");
    }

    #[test]
    fn tag_lines_keep_the_heading_they_sit_under() {
        let body = "## Ideas\n#work\n- a weekly digest of finished tasks by email\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].text,
            "(under \"Ideas\") a weekly digest of finished tasks by email"
        );

        // A tag right under an idea is not a heading, so it stays with that idea.
        let body = "## Ideas\n- a browser extension that shows tokens left\n#project/sleepytoken\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(items.len(), 1);
        assert!(items[0].text.ends_with("tokens left #project/sleepytoken"));

        assert_eq!(heading_text("## Ideas").as_deref(), Some("Ideas"));
        assert_eq!(heading_text("## Ideas ##").as_deref(), Some("Ideas"));
        assert_eq!(heading_text("## Ideas #").as_deref(), Some("Ideas"));
        assert_eq!(heading_text("## Learn C#").as_deref(), Some("Learn C#"));
        assert_eq!(heading_text("#").as_deref(), Some(""));
        // Emphasis marks and wiki link brackets are not part of the name (#327).
        assert_eq!(
            heading_text("## **Next steps**").as_deref(),
            Some("Next steps")
        );
        assert_eq!(
            heading_text("## __Next steps__").as_deref(),
            Some("Next steps")
        );
        assert_eq!(heading_text("## [[Someday]]").as_deref(), Some("Someday"));
        assert_eq!(heading_text("## [[Page|Alias]]").as_deref(), Some("Alias"));
        assert_eq!(heading_text("## _Ideas_").as_deref(), Some("Ideas"));
        assert_eq!(heading_text("## *Ideas*").as_deref(), Some("Ideas"));
        assert_eq!(heading_text("## ***Ideas***").as_deref(), Some("Ideas"));
        assert_eq!(
            heading_text("## **[[Someday]]** _maybe_").as_deref(),
            Some("Someday maybe")
        );
        assert_eq!(
            heading_text("## snake_case notes").as_deref(),
            Some("snake_case notes")
        );
        assert_eq!(
            heading_text("## 2*3 and a * b").as_deref(),
            Some("2*3 and a * b")
        );
        assert_eq!(heading_text("#work"), None);
        assert_eq!(heading_text("####### seven marks"), None);
    }

    #[test]
    fn a_list_under_an_emphasised_heading_is_read() {
        let body = "## **Next steps**
- write the import script for old notes

## [[Someday]]
- port my blog to a static site generator

## _Ideas_
- a weather map for my running routes
";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Next steps\") write the import script for old notes",
                "(under \"Someday\") port my blog to a static site generator",
                "(under \"Ideas\") a weather map for my running routes",
            ]
        );

        let grouped = "## Ideas\n### Kite\n- a kite designer app for the beach\n### Garden\n- a planner for the spring beds\n## Shopping\n- a pair of new running shoes\n";
        let items = lines_with_ideas(grouped, "markdown", "ideas.md", Local::now(), None);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Kite\") a kite designer app for the beach",
                "(under \"Garden\") a planner for the spring beds",
            ]
        );
    }

    #[test]
    fn setext_headings_set_the_heading() {
        for underline in ["=====", "-----"] {
            let body = format!(
                "Ideas\n{underline}\n\n- Add a weekly digest of finished tasks\n- Build a tiny menu bar token meter\n"
            );
            let items = lines_with_ideas(&body, "markdown", "notes.md", Local::now(), None);
            assert_eq!(items.len(), 2, "{underline}");
            assert_eq!(
                items[0].text,
                "(under \"Ideas\") Add a weekly digest of finished tasks"
            );
            assert_eq!(items[1].location, "notes.md:5");
        }

        let body = "## Ideas\n\n---\n\n- Add a weekly digest of finished tasks\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(items.len(), 1);
        assert!(items[0].text.starts_with("(under \"Ideas\")"));

        let body = "---\ntags: plans\n---\n- Add a weekly digest of finished tasks\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert!(items.is_empty());

        // A `next:` key is front matter, not a `Next:` idea, and the closing `---` is skipped too (#167).
        let body = "---\ndate: 2026-12-12\nprevious: \"[[2026-12-11]]\"\nnext: \"[[2026-12-13]]\"\n---\nQuiet day, mostly reviews.\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert!(items.is_empty());

        let body = "---\ndate: 2026-12-12\nnext: \"[[2026-12-13]]\"\n---\n- [ ] Add a weekly digest of finished tasks\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "Add a weekly digest of finished tasks");

        // Front matter after a byte order mark is still front matter (#207).
        let body = "\u{feff}---\ndate: 2026-12-12\nnext: \"[[2026-12-13]]\"\n---\n- [ ] Add a weekly digest of finished tasks\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "Add a weekly digest of finished tasks");
        assert_eq!(items[0].location, "notes.md:5");
    }

    #[test]
    fn logseq_heading_blocks_set_the_heading() {
        // In Logseq a heading is a list item, with its children indented under it (#334).
        let body = "- ## Ideas\n\t- Build a timer app that tracks pomodoros\n\t- Add a weekly digest of finished tasks\n- #work\n\t- Draw a chart of tokens used per night\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Ideas\") Build a timer app that tracks pomodoros",
                "(under \"Ideas\") Add a weekly digest of finished tasks",
                // `- #work` is a tag, not a heading, so it does not change the heading.
                "(under \"Ideas\") Draw a chart of tokens used per night",
            ]
        );
    }

    #[test]
    fn fenced_examples_do_not_become_ideas_or_extend_the_previous_one() {
        let cases = [
            "~~~~markdown\nIdea: example inside the tilde block\n```\nIdea: still in the tilde block\n~~~\nIdea: a short fence does not close the block\n~~~~ example\nIdea: a closing fence cannot have a language\n~~~~~",
            "````markdown\nIdea: example inside the backtick block\n```\nIdea: still in the backtick block\n````",
            "> ```markdown\n> - [ ] Example inside a quoted block\n> ```",
            "```markdown\n> ```\nIdea: still in the outer block\n```",
            "> ~~~\n> Idea: the fence ends with the quote",
        ];
        for fence in cases {
            let body = format!("Idea: Add export settings\n{fence}\nIdea: Add a print layout");
            let items = lines_with_ideas(&body, "markdown", "notes.md", Local::now(), None);
            let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
            assert_eq!(
                texts,
                ["Idea: Add export settings", "Idea: Add a print layout"]
            );
        }

        // Logseq writes Org blocks in Markdown pages (#338): nothing inside a comment or
        // example block is read or sets a heading, and a quote marker under a task is
        // not glued onto it.
        let body = "- Old plan, kept for reference\n  #+BEGIN_COMMENT\n  TODO: Rewrite the scheduler in Go\n  #+END_COMMENT\n- Example for the docs\n  #+BEGIN_EXAMPLE\n  # TODO: replace this with the real install command\n  #+END_EXAMPLE\n- TODO Write the release notes for the beta\n  #+BEGIN_QUOTE\n  Keep it short\n  #+END_QUOTE\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(texts, ["Write the release notes for the beta"]);

        // The other skipped blocks, in any case, end only at their matching `#+END_`
        // line, and a stray marker is not glued onto the task above it either.
        let body = "- [ ] Write the release notes for the beta\n#+END_QUOTE\n#+begin_src rust\nTODO: example code, not an idea\n#+END_EXAMPLE\n# Still code, not a heading\n#+End_Src\n#+BEGIN_QUERY\nTODO: a query, not an idea\n#+END_QUERY\n#+BEGIN_EXPORT html\nTODO: exported, not an idea\n#+END_EXPORT\n- [ ] Build a tiny menu bar token meter\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Write the release notes for the beta",
                "Build a tiny menu bar token meter",
            ]
        );
    }

    #[test]
    fn task_signs_are_dropped_wherever_they_sit() {
        assert_eq!(without_task_signs("Plain task"), "Plain task");
        assert_eq!(
            without_task_signs("⏫ Write notes 📅 2026-12-18"),
            "Write notes"
        );
        assert_eq!(
            without_task_signs("Write notes 📅2026-12-18"),
            "Write notes"
        );
        assert_eq!(
            without_task_signs("Write 📅\u{fe0f} 2026-12-18 notes ⏳ 2026-12-20"),
            "Write notes"
        );
        // A recognisable recurrence rule is dropped, wherever it sits.
        assert_eq!(
            without_task_signs("Write the weekly changelog 🔁 every week on Friday 📅 2026-12-18"),
            "Write the weekly changelog"
        );
        assert_eq!(
            without_task_signs("Back up the photo library 🔁 every month when done"),
            "Back up the photo library"
        );
        assert_eq!(
            without_task_signs(
                "Water the plants 🔁 every 2 weeks on Tuesday, Thursday when done 📅 2026-12-18"
            ),
            "Water the plants"
        );
        assert_eq!(
            without_task_signs("Pay the rent 🔁 every month on the last Friday"),
            "Pay the rent"
        );
        assert_eq!(
            without_task_signs("Call the bank about the new card (@2026-12-18 10:00)"),
            "Call the bank about the new card"
        );
        assert_eq!(
            without_task_signs("Send the invoice to Acme (@2026-12-20)"),
            "Send the invoice to Acme"
        );
        assert_eq!(
            without_task_signs("Review PR with (@alice)"),
            "Review PR with (@alice)"
        );
        // A weekday or month name as the unit is a rule too.
        assert_eq!(
            without_task_signs("Write the weekly changelog 🔁 every Monday 📅 2026-12-18"),
            "Write the weekly changelog"
        );
        assert_eq!(
            without_task_signs("Renew the domain 🔁 every January when done"),
            "Renew the domain"
        );
        assert_eq!(
            without_task_signs("File the annual report 🔁 every January 15th #admin"),
            "File the annual report #admin"
        );
        // A sign after a rule is dropped on its own; a tag or plain text after it stays.
        assert_eq!(
            without_task_signs("Back up the photo library 🔁 every month 🏁 delete"),
            "Back up the photo library"
        );
        assert_eq!(
            without_task_signs("Back up the photo library 🔁 every month #home"),
            "Back up the photo library #home"
        );
        // A `🔁` with no recognisable rule after it is prose and stays, with its text.
        assert_eq!(
            without_task_signs("Add a 🔁 repeat button to the player"),
            "Add a 🔁 repeat button to the player"
        );
        assert_eq!(without_task_signs("Add a 🔁 button"), "Add a 🔁 button");
        assert_eq!(
            without_task_signs("Repeat 🔁 every banana"),
            "Repeat 🔁 every banana"
        );
        // A date sign with no date after it, or a date with extra digits, stays.
        assert_eq!(without_task_signs("Write 📅 soon"), "Write 📅 soon");
        assert_eq!(
            without_task_signs("Write 📅 2026-12-181"),
            "Write 📅 2026-12-181"
        );
        assert_eq!(
            without_task_signs("Publish the beta build 🆔 beta1"),
            "Publish the beta build"
        );
        assert_eq!(
            without_task_signs("Announce the beta on the blog ⛔ beta1"),
            "Announce the beta on the blog"
        );
        assert_eq!(
            without_task_signs("Email the beta testers ⛔ beta-1,blog_2 🏁 delete"),
            "Email the beta testers"
        );
        // Spaces around the commas of a dependency list are part of the field.
        assert_eq!(
            without_task_signs("Email the beta testers ⛔ beta-1, blog_2"),
            "Email the beta testers"
        );
        assert_eq!(
            without_task_signs("Email the beta testers ⛔ beta-1 , blog_2 🏁 delete"),
            "Email the beta testers"
        );
        assert_eq!(without_task_signs("Tidy the desk 🏁 keep"), "Tidy the desk");
        // An id or done sign with no value after it stays.
        assert_eq!(without_task_signs("Write 🆔"), "Write 🆔");
        assert_eq!(without_task_signs("Write 🏁 later"), "Write 🏁 later");
        assert_eq!(
            without_task_signs("Draft the launch post [due:: 2026-12-18] [priority:: high]"),
            "Draft the launch post"
        );
        assert_eq!(
            without_task_signs("Clean up the inbox (repeat:: every day)"),
            "Clean up the inbox"
        );
        // Brackets that are not a Dataview field stay.
        assert_eq!(
            without_task_signs("Read [draft] notes on [[Page]] (see the Foo::bar docs)"),
            "Read [draft] notes on [[Page]] (see the Foo::bar docs)"
        );
        // A value with nested brackets, like a link, ends at the matching close.
        assert_eq!(
            without_task_signs("Write the post [project:: [[Blog]]] today"),
            "Write the post today"
        );
        // A field-shaped example inside a code span is content and stays.
        assert_eq!(
            without_task_signs("Document `[due:: tomorrow]` syntax [due:: 2026-12-18]"),
            "Document `[due:: tomorrow]` syntax"
        );
        // Both formats on one line are dropped together.
        assert_eq!(
            without_task_signs("Ship it ⛔ beta-1, blog_2 [due:: 2026-12-18] 🏁 delete"),
            "Ship it"
        );
        // A sign inside a code span is content too; the real one after it drops.
        assert_eq!(
            without_task_signs("Document `⛔ beta1` syntax ⛔ beta1"),
            "Document `⛔ beta1` syntax"
        );
        // A sign inside a Dataview value goes with the field.
        assert_eq!(
            without_task_signs("Write [note:: ⛔ beta1] today"),
            "Write today"
        );
        // The continuation line of a task is cleaned too.
        let body =
            "- [ ] Write the release notes for the beta\n  see the changelog 📅 2026-12-18 🔼\n";
        let items = lines_with_ideas(body, "markdown", "plans.md", Local::now(), None);
        assert_eq!(
            items[0].text,
            "Write the release notes for the beta see the changelog"
        );
    }

    #[test]
    fn spaced_thematic_breaks_are_not_list_items() {
        // A spaced break like `- - - -` or `* * * *` could also start a list item, but Markdown
        // reads it as a break, so it is no idea under `## Ideas` or in a `[!todo]` callout.
        let body = "## Ideas\n- Build a sync page for notes\n\n- - - - - - - - - - - -\n* * * * * * * * * * * *\n- * * * stars before words stay an idea\n> [!todo]\n> * * * * * * * * * * * *\n> - Export the weekly report as PDF\n";
        let items = lines_with_ideas(body, "markdown", "ideas.md", Local::now(), None);
        let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Ideas\") Build a sync page for notes",
                "(under \"Ideas\") * * * stars before words stay an idea",
                "(under \"Ideas\") Export the weekly report as PDF",
            ]
        );
    }

    #[test]
    fn inline_backticks_do_not_open_a_code_fence() {
        let body = "```inline code here```\nIdea: Add a font picker\n";
        let items = lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "Idea: Add a font picker");
    }

    #[test]
    fn unclosed_backtick_run_does_not_misalign_later_code_span() {
        let input = "Document ``unclosed and `[due:: 2026-12-18]` syntax";
        assert_eq!(without_task_signs(input), input);
    }
}
