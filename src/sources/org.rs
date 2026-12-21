//! Org-mode files: open TODO entries (with the file's own `#+TODO:` keywords),
//! checkboxes and idea lines, and recent plain notes as whole snippets.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{DateTime, Local, NaiveDate, TimeZone};
use regex::Regex;
use walkdir::WalkDir;

use super::Item;
use crate::config::Config;
use crate::ideas;
use crate::util;

/// Keywords that mark reference material rather than an action.
const NOTE_KEYWORDS: &[&str] = &["REF", "REFERENCE", "NOTE", "NOTES"];

/// Largest file read, like the other note sources.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Most org items handed to ranking.
const MAX_ITEMS: usize = 2000;

/// Deepest folder level searched under a notes or org folder.
pub const MAX_DEPTH: usize = 8;

#[derive(Debug)]
struct Keywords {
    open: Vec<String>,
    done: Vec<String>,
}

fn is_heading(line: &str) -> bool {
    let stars = line.bytes().take_while(|&b| b == b'*').count();
    stars > 0 && matches!(line.as_bytes().get(stars), Some(b' ' | b'\t'))
}

/// Blank out `#+begin_NAME` … `#+end_NAME` blocks (and `#+begin:` … `#+end:` dynamic
/// blocks), keeping line numbers. A block counts only when its own end marker comes
/// before the next heading, as in Org, so an unclosed example hides nothing.
fn mask_blocks<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    // End marker a line opens a block with, if any.
    fn opener(line: &str) -> Option<String> {
        let t = line.trim_start();
        if !t.starts_with("#+") {
            return None;
        }
        let t = t.trim_end().to_ascii_lowercase();
        if let Some(rest) = t.strip_prefix("#+begin_") {
            Some(format!(
                "#+end_{}",
                rest.split_whitespace().next().unwrap_or("")
            ))
        } else if t.starts_with("#+begin:") {
            Some("#+end:".into())
        } else {
            None
        }
    }
    // Marker a line closes a block with, if any.
    fn closer(line: &str) -> Option<String> {
        let t = line.trim();
        if !t.starts_with("#+") {
            return None;
        }
        let t = t.to_ascii_lowercase();
        if t.starts_with("#+end:") {
            Some("#+end:".into())
        } else {
            t.starts_with("#+end_").then_some(t)
        }
    }

    let mut out = lines.to_vec();
    let mut section_start = 0;
    while section_start < lines.len() {
        let section_end = (section_start + 1..lines.len())
            .find(|&i| is_heading(lines[i]))
            .unwrap_or(lines.len());
        // Closers of this section by marker, in order: one pass, no rescans.
        let mut closers: std::collections::HashMap<String, std::collections::VecDeque<usize>> =
            std::collections::HashMap::new();
        for (i, line) in lines
            .iter()
            .enumerate()
            .take(section_end)
            .skip(section_start)
        {
            if let Some(marker) = closer(line) {
                closers.entry(marker).or_default().push_back(i);
            }
        }
        let mut i = section_start;
        while i < section_end {
            if let Some(marker) = opener(lines[i])
                && let Some(queue) = closers.get_mut(&marker)
            {
                while queue.front().is_some_and(|&c| c <= i) {
                    queue.pop_front();
                }
                if let Some(end) = queue.pop_front() {
                    for line in &mut out[i..=end] {
                        *line = "";
                    }
                    i = end + 1;
                    continue;
                }
            }
            i += 1;
        }
        section_start = section_end;
    }
    out
}

/// Workflow keywords from `#+TODO:` lines anywhere in the file, as Org reads them.
/// In each sequence the words after `|` are done states; with no done word, the last
/// word is the done state.
fn keywords(lines: &[&str]) -> Keywords {
    let mut open = Vec::new();
    let mut done = Vec::new();
    for line in lines {
        // Org allows indentation before in-buffer settings.
        let line = line.trim_start();
        let lower = line.to_ascii_lowercase();
        let Some(rest) = ["#+todo:", "#+seq_todo:", "#+typ_todo:"]
            .iter()
            .find_map(|p| lower.starts_with(p).then(|| &line[p.len()..]))
        else {
            continue;
        };
        let words: Vec<&str> = rest
            .split_whitespace()
            .map(|w| w.split('(').next().unwrap_or(w))
            .filter(|w| !w.is_empty())
            .collect();
        // As in Org: words after `|` are done; with no `|`, the last word is done;
        // `|` with nothing after it makes no word of that sequence done.
        let (before, after) = match words.iter().position(|w| *w == "|") {
            Some(bar) => (words[..bar].to_vec(), words[bar + 1..].to_vec()),
            None => match words.split_last() {
                Some((last, rest)) => (rest.to_vec(), vec![*last]),
                None => (Vec::new(), Vec::new()),
            },
        };
        open.extend(before.into_iter().map(String::from));
        done.extend(after.into_iter().map(String::from));
    }
    if open.is_empty() && done.is_empty() {
        open.extend(
            [
                "TODO",
                "LATER",
                "NOW",
                "DOING",
                "WAITING",
                "WAIT",
                "STARTED",
                "IN-PROGRESS",
            ]
            .into_iter()
            .map(String::from),
        );
        done.extend(
            ["DONE", "CANCELED", "CANCELLED"]
                .into_iter()
                .map(String::from),
        );
    } else if done.is_empty()
        && let Some(last) = open.pop()
    {
        // No done state anywhere in the file: Org makes the last keyword one.
        done.push(last);
    }
    Keywords { open, done }
}

/// True when `#+FILETAGS:` gives the whole file the `ARCHIVE` tag.
fn file_archived(lines: &[&str]) -> bool {
    lines.iter().any(|l| {
        let l = l.trim_start();
        l.to_ascii_lowercase().starts_with("#+filetags:")
            && l["#+filetags:".len()..]
                .split(|c: char| c == ':' || c.is_whitespace())
                .any(|t| t == "ARCHIVE")
    })
}

struct Heading<'a> {
    level: usize,
    keyword: Option<&'a str>,
    title: String,
    tags: Vec<String>,
    /// `COMMENT` headings comment out their whole subtree.
    comment: bool,
}

fn valid_tags(tail: &str) -> Option<Vec<String>> {
    let inner = tail.strip_prefix(':')?.strip_suffix(':')?;
    let tags: Vec<String> = inner.split(':').map(String::from).collect();
    tags.iter()
        .all(|t| {
            !t.is_empty()
                && t.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '%'))
        })
        .then_some(tags)
}

fn heading<'a>(line: &'a str, kw: &Keywords) -> Option<Heading<'a>> {
    if !is_heading(line) {
        return None;
    }
    let level = line.bytes().take_while(|&b| b == b'*').count();
    let mut rest = line[level..].trim();
    let mut keyword = None;
    let (first, after) = rest.split_once([' ', '\t']).unwrap_or((rest, ""));
    if kw.open.iter().chain(kw.done.iter()).any(|k| k == first) {
        keyword = Some(first);
        rest = after.trim();
    }
    // Priority cookie: [#A] or a number such as [#27].
    if let Some(after) = rest.strip_prefix("[#")
        && let Some(end) = after.find(']')
        && end > 0
        && after[..end].chars().all(|c| c.is_ascii_alphanumeric())
    {
        rest = after[end + 1..].trim_start();
    }
    let comment = rest == "COMMENT" || rest.starts_with("COMMENT ");
    if comment {
        rest = rest["COMMENT".len()..].trim_start();
    }
    let mut title = rest.to_string();
    let mut tags = Vec::new();
    let tail_start = title.rfind([' ', '\t']).map_or(0, |i| i + 1);
    if let Some(found) = valid_tags(&title[tail_start..]) {
        tags = found;
        title.truncate(tail_start);
    }
    // Timestamps are appointment dates, not the task; `latest_date` still reads
    // them from the raw lines. Other brackets, such as [draft] or a link, stay.
    let title = strip_timestamps(&title);
    // Statistics cookies such as [1/3], [50%], [/] or [%] are progress counters, not the task.
    let title = cookie_re()
        .split(&title)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Some(Heading {
        level,
        keyword,
        title,
        tags,
        comment,
    })
}

/// The title with active and inactive timestamps removed, wherever they sit.
/// A range (`<a>--<b>`) loses its `--` too; a time range inside one timestamp
/// is already part of the `date_re` match.
fn strip_timestamps(title: &str) -> String {
    let mut parts = Vec::new();
    let mut last = 0;
    let mut after_stamp = false;
    // A date inside a link is link text, not a timestamp: [[2020-01-01]] and
    // [[file:notes.org][2020-01-01]] keep their date.
    let links: Vec<_> = link_re()
        .find_iter(title)
        .map(|m| (m.start(), m.end()))
        .collect();
    for m in date_re()
        .find_iter(title)
        .filter(|m| !links.iter().any(|&(a, b)| a <= m.start() && m.end() <= b))
    {
        let before = &title[last..m.start()];
        // Only a `--` sitting between two stamps is a range connector.
        if !(after_stamp && before.trim() == "--") && !before.trim().is_empty() {
            parts.push(before.trim());
        }
        last = m.end();
        after_stamp = true;
    }
    let tail = &title[last..];
    if !tail.trim().is_empty() {
        parts.push(tail.trim());
    }
    parts.join(" ")
}

/// An Org statistics cookie: `[1/3]`, `[50%]`, or the empty `[/]` and `[%]`.
fn cookie_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\[[0-9]*(?:/[0-9]*|%)\]").expect("cookie regex"))
}

/// An Org timestamp: `[2026-12-09 Wed]`, `<2026-12-09 Wed 10:00>` or a bare date in brackets.
fn date_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"[\[<]([0-9]{4})-([0-9]{2})-([0-9]{2})(?:[ \t][^\]>\n]*)?[\]>]")
            .expect("date regex")
    })
}

/// `[[target][description]]` or `[[target]]`; targets may escape brackets and
/// descriptions may hold one level of balanced brackets.
fn link_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"\[\[((?:[^\]\\]|\\.)+)\](?:\[((?:[^\[\]]|\[[^\[\]]*\])+)\])?\]")
            .expect("link regex")
    })
}

/// An Org footnote reference `[fn:NAME]` (letters, digits, `-` and `_`), with the
/// spaces before it, so removing it leaves no double space or space before punctuation.
fn footnote_ref_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\s*\[fn:[A-Za-z0-9_-]+\]").expect("footnote regex"))
}

/// A footnote definition starts a line with `[fn:NAME]`.
fn footnote_def_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\[fn:[A-Za-z0-9_-]+\]").expect("footnote regex"))
}

/// Org links read as their description, or their target when there is none, and
/// footnote references are dropped.
fn plain(text: &str) -> String {
    let text = link_re().replace_all(text, |c: &regex::Captures| match c.get(2) {
        Some(desc) => desc.as_str().to_string(),
        None => c[1].replace("\\[", "[").replace("\\]", "]"),
    });
    footnote_ref_re().replace_all(&text, "").into_owned()
}

/// The newest past date stamped on these lines. Property and logbook drawers count:
/// `:CREATED:` and state changes are real entry dates.
fn latest_date(lines: &[&str]) -> Option<DateTime<Local>> {
    let today = Local::now().date_naive();
    let mut best: Option<NaiveDate> = None;
    for line in lines {
        // Links are read as their text first, so a target like [[2020-01-01][…]] is no date.
        let line = plain(line);
        for c in date_re().captures_iter(&line) {
            let (Ok(y), Ok(m), Ok(d)) = (c[1].parse(), c[2].parse(), c[3].parse()) else {
                continue;
            };
            // Ignore future dates (scheduled/deadline): they do not say when it was written.
            if let Some(d) = NaiveDate::from_ymd_opt(y, m, d)
                && d <= today
                && best.is_none_or(|b| d > b)
            {
                best = Some(d);
            }
        }
    }
    best.and_then(|d| {
        Local
            .from_local_datetime(&d.and_hms_opt(12, 0, 0)?)
            .single()
    })
}

/// The line with leading timestamps and ranges (`[a]--[b]`) removed.
fn strip_stamps(line: &str) -> &str {
    let mut rest = line.trim();
    while let Some(m) = date_re().find(rest) {
        if m.start() != 0 {
            break;
        }
        rest = rest[m.end()..].trim_start();
        rest = rest.strip_prefix("--").unwrap_or(rest).trim_start();
    }
    rest
}

/// Lines inside real drawers (`:NAME:` … `:END:` within the entry), to skip.
fn drawer_mask(body: &[&str]) -> Vec<bool> {
    static R: OnceLock<Regex> = OnceLock::new();
    let opener = R.get_or_init(|| Regex::new(r"^:[A-Za-z0-9_-]+:$").expect("drawer regex"));
    let mut hidden = vec![false; body.len()];
    let mut i = 0;
    while i < body.len() {
        let t = body[i].trim();
        if opener.is_match(t) && !t.eq_ignore_ascii_case(":end:") {
            let close = body[i + 1..]
                .iter()
                .position(|l| l.trim().eq_ignore_ascii_case(":end:"));
            if let Some(n) = close {
                let end = i + 1 + n;
                hidden[i..=end].fill(true);
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    hidden
}

fn indent(raw: &str) -> usize {
    raw.len() - raw.trim_start().len()
}

/// A plain-list item: `-`, `+` or (indented) `*` bullet, or a `1.` / `1)` / `a.` counter,
/// then whitespace. Returns the text after the bullet.
fn list_item(raw: &str) -> Option<&str> {
    let line = raw.trim_start();
    let bullet_len = match line.as_bytes().first()? {
        b'-' | b'+' => 1,
        b'*' if indent(raw) > 0 => 1,
        _ => {
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            let n = if digits > 0 {
                digits
            } else if line.as_bytes()[0].is_ascii_alphabetic() {
                1
            } else {
                return None;
            };
            if !matches!(line.as_bytes().get(n), Some(b'.' | b')')) {
                return None;
            }
            n + 1
        }
    };
    let after = &line[bullet_len..];
    if after.is_empty() {
        return Some("");
    }
    after.starts_with([' ', '\t']).then(|| after.trim_start())
}

/// A checkbox item: list item, optional `[@N]` counter, then `[ ]`, `[-]`, `[X]` or `[x]`
/// followed by whitespace or the end of the line. Returns the text and whether it is open.
fn checkbox(raw: &str) -> Option<(&str, bool)> {
    let mut rest = list_item(raw)?;
    if rest.starts_with("[@")
        && let Some(end) = rest.find(']')
    {
        rest = rest[end + 1..].trim_start();
    }
    for (mark, open) in [("[ ]", true), ("[-]", true), ("[X]", false), ("[x]", false)] {
        if let Some(text) = rest.strip_prefix(mark)
            && (text.is_empty() || text.starts_with([' ', '\t']))
        {
            return Some((text.trim(), open));
        }
    }
    None
}

/// Whether an Org item's text is struck through whole, `+text+` with no other `+` inside.
fn struck_whole(text: &str) -> bool {
    text.len() > 2
        && text.starts_with('+')
        && text.ends_with('+')
        && !text[1..text.len() - 1].contains('+')
}

fn is_planning(line: &str) -> bool {
    ["SCHEDULED:", "DEADLINE:", "CLOSED:"]
        .iter()
        .any(|p| line.starts_with(p))
}

/// An Org table rule such as `|------+-------|`, which draws the table but says nothing.
fn is_table_rule(line: &str) -> bool {
    line.starts_with("|-") && line.chars().all(|c| matches!(c, '|' | '-' | '+'))
}

const MAX_CONTINUATION_LINES: usize = 2;

fn plain_idea(raw: &str) -> Option<&str> {
    list_item(raw)
        .map(str::trim_end)
        .filter(|text| text.chars().count() >= 12)
}

/// Body text worth showing: no drawers, keyword lines, planning lines, table rules,
/// timestamps, or checkbox and idea items (with their continuation lines), which are
/// ideas of their own.
fn prose<'a>(body: &[&'a str], under_ideas: bool) -> Vec<&'a str> {
    let hidden = drawer_mask(body);
    let mut out = Vec::new();
    let mut item = None;
    for (i, (raw, hide)) in body.iter().zip(hidden).enumerate() {
        let line = raw.trim();
        if hide || line.is_empty() {
            item = None;
            continue;
        }
        if let Some((level, end)) = item {
            if i <= end && indent(raw) > level && list_item(raw).is_none() {
                continue;
            }
            item = None;
        }
        if checkbox(raw).is_some() || ideas::starts_like_idea(line) {
            item = Some((indent(raw), body.len()));
            continue;
        }
        if under_ideas && plain_idea(raw).is_some() {
            // Keep any prose beyond the lines included in the extracted idea.
            item = Some((indent(raw), i + MAX_CONTINUATION_LINES));
            continue;
        }
        // Org comments (`#`, `# …`, `#+…`) and fixed-width lines (`:`, `: …`) are
        // not task text. Drawer lines such as `:END:` and tag-like lines such as
        // `:label:extra:` start with neither, so they are handled as before.
        if line == "#"
            || line.starts_with("#+")
            || line.starts_with("# ")
            || line == ":"
            || line.starts_with(": ")
            || is_planning(line)
            || is_table_rule(line)
            || footnote_def_re().is_match(raw)
        {
            continue;
        }
        let text = strip_stamps(line);
        if !text.is_empty() {
            out.push(text);
        }
    }
    out
}

fn snippet(parts: &[String], body: &[&str], max: usize) -> String {
    let mut text = plain(&parts.join(" "));
    for line in body {
        if text.chars().count() >= max {
            break;
        }
        text.push(' ');
        text.push_str(&plain(line));
    }
    util::cut(&text, max)
}

/// `(under "parent")`, naming the nearest titled heading above, as the markdown
/// source does. A longer path would add shared words that make ranking merge
/// different tasks under the same branch.
fn context(path: &[String]) -> String {
    match path.iter().rev().find(|p| !p.is_empty()) {
        Some(parent) => format!("(under \"{parent}\") "),
        None => String::new(),
    }
}

/// The text after an idea marker such as `TODO:` or `Next -`.
fn label_text(line: &str) -> &str {
    line.find([':', '-', '–'])
        .map_or("", |i| line[i..].trim_start_matches([':', '-', '–']).trim())
}

pub fn parse(
    body: &str,
    source: &str,
    location: &str,
    file_when: DateTime<Local>,
    note_days: u32,
) -> Vec<Item> {
    let body = body.strip_prefix('\u{feff}').unwrap_or(body);
    let raw_lines: Vec<&str> = body.lines().collect();
    // Block contents are blanked once here, so no later step sees examples.
    let lines = mask_blocks(&raw_lines);
    let kw = keywords(&lines);
    let mut out = Vec::new();
    if file_archived(&lines) {
        return out;
    }

    let mut starts: Vec<usize> = (0..lines.len())
        .filter(|&i| heading(lines[i], &kw).is_some())
        .collect();
    let preamble_end = starts.first().copied().unwrap_or(lines.len());
    starts.push(lines.len());

    let push = |out: &mut Vec<Item>, line_no: usize, text: String, when, weight: f64| {
        out.push(Item {
            source: source.to_string(),
            location: format!("{location}:{}", line_no + 1),
            text,
            when,
            repo: None,
            weight,
            ended_with: None,
        });
    };

    let note_ok = |when: DateTime<Local>| util::age_days(when) <= f64::from(note_days);

    // File-level note: #+title plus the text before the first heading.
    {
        let pre = &lines[..preamble_end];
        let title = pre.iter().find_map(|l| {
            let l = l.trim_start();
            l.to_ascii_lowercase()
                .starts_with("#+title:")
                .then(|| l["#+title:".len()..].trim().to_string())
        });
        let text = prose(pre, false);
        let chars: usize = text.iter().map(|l| l.chars().count()).sum();
        let when = latest_date(pre).unwrap_or(file_when);
        if chars >= 60 && note_ok(when) {
            let head = title.unwrap_or_default();
            let snip = snippet(&[head], &text, 500);
            let weight = 0.75 + 0.5 * ideas::marker_weight(&snip);
            push(&mut out, 0, snip, when, weight);
        }
        checkbox_lines(pre, 0, &[], false, when, |n, t, w, wt| {
            push(&mut out, n, t, w, wt)
        });
    }

    // Ancestors: (level, title, done, archived or commented out).
    let mut stack: Vec<(usize, String, bool)> = Vec::new();
    for pair in starts.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let Some(h) = heading(lines[start], &kw) else {
            continue;
        };
        while stack.last().is_some_and(|(lvl, _, _)| *lvl >= h.level) {
            stack.pop();
        }
        let done = h.keyword.is_some_and(|k| kw.done.iter().any(|d| d == k));
        let archived = h.tags.iter().any(|t| t == "ARCHIVE");
        let dead = done || archived || h.comment || stack.iter().any(|(_, _, d)| *d);
        let path: Vec<String> = stack.iter().map(|(_, t, _)| t.clone()).collect();
        stack.push((h.level, h.title.clone(), dead));
        if dead {
            continue;
        }

        let body = &lines[start + 1..end];
        let when = latest_date(&lines[start..end]).unwrap_or(file_when);
        let under_ideas = ideas::idea_heading(&h.title);
        let text = prose(body, under_ideas);
        let tags = if h.tags.is_empty() {
            String::new()
        } else {
            format!(" :{}:", h.tags.join(":"))
        };

        match h.keyword {
            Some(k) if !NOTE_KEYWORDS.iter().any(|n| n.eq_ignore_ascii_case(k)) => {
                // A short title can still carry a task when the body explains it;
                // the ranker drops what stays too short.
                if !h.title.is_empty() || !text.is_empty() {
                    let waiting = ["WAIT", "WAITING"]
                        .iter()
                        .any(|w| w.eq_ignore_ascii_case(k));
                    let weight = if waiting { 2.0 } else { 3.0 };
                    let head = format!("{}{k}: {}{tags}", context(&path), h.title);
                    push(&mut out, start, snippet(&[head], &text, 500), when, weight);
                }
            }
            _ => {
                let chars: usize = text.iter().map(|l| l.chars().count()).sum();
                if h.title.chars().count() >= 4 && chars >= 40 && note_ok(when) {
                    let head = format!("{}{}{tags}", context(&path), h.title);
                    let snip = snippet(&[head], &text, 500);
                    let weight = 0.75 + 0.5 * ideas::marker_weight(&snip);
                    push(&mut out, start, snip, when, weight);
                }
            }
        }
        let mut full = path.clone();
        full.push(h.title.clone());
        checkbox_lines(body, start + 1, &full, under_ideas, when, |n, t, w, wt| {
            push(&mut out, n, t, w, wt)
        });
    }
    out
}

/// Open checkboxes, explicit idea markers and plain lists under idea headings.
/// Each item takes up to two continuation lines and its own timestamp if present.
fn checkbox_lines(
    body: &[&str],
    offset: usize,
    path: &[String],
    under_ideas: bool,
    when: DateTime<Local>,
    mut push: impl FnMut(usize, String, DateTime<Local>, f64),
) {
    let hidden = drawer_mask(body);
    let mut next_item = 0;
    for (i, raw) in body.iter().enumerate() {
        if i < next_item || hidden[i] {
            continue;
        }
        let line = raw.trim();
        let (text, weight) = match checkbox(raw) {
            // `+text+` is Org strikethrough: an open box struck through whole was crossed out.
            Some((rest, true)) if struck_whole(rest) => continue,
            Some((rest, true)) if rest.chars().count() >= 8 => (rest, 3.0),
            Some(_) => continue,
            // A bare label such as `Next steps:` is not an idea by itself.
            None if ideas::starts_like_idea(line) => {
                let marker = list_item(raw).unwrap_or(line);
                if label_text(marker).chars().count() < 8 {
                    continue;
                }
                (marker, 2.5)
            }
            None if under_ideas => {
                let Some(text) = plain_idea(raw) else {
                    continue;
                };
                if struck_whole(text) || ideas::bare_label(text) {
                    continue;
                }
                (text, 2.5)
            }
            None => continue,
        };
        let more: Vec<&str> = body[i + 1..]
            .iter()
            .zip(&hidden[i + 1..])
            .take_while(|(l, h)| {
                !**h && !l.trim().is_empty() && indent(l) > indent(raw) && list_item(l).is_none()
            })
            .map(|(l, _)| l.trim())
            .take(MAX_CONTINUATION_LINES)
            .collect();
        if under_ideas {
            next_item = i + 1 + more.len();
        }
        let mut own = vec![*raw];
        own.extend(&more);
        let item_when = latest_date(&own).unwrap_or(when);
        let mut full = format!("{}{}", context(path), text);
        for m in more.into_iter().filter(|line| !is_planning(line)) {
            full.push(' ');
            full.push_str(m);
        }
        push(offset + i, util::cut(&plain(&full), 500), item_when, weight);
    }
}

/// Org folders, plus files listed by name in `sources.org`.
fn org_dirs(cfg: &Config) -> Vec<PathBuf> {
    let explicit = !cfg.sources.org.is_empty();
    let list = if !explicit {
        let mut v: Vec<String> = cfg.sources.markdown.clone();
        if v.is_empty() {
            v = ["~/org", "~/Org", "~/Documents/org", "~/notes", "~/Notes"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        }
        v
    } else {
        cfg.sources.org.clone()
    };
    let mut dirs: Vec<PathBuf> = list.iter().map(|d| util::expand(d)).collect();
    dirs.retain(|d| d.is_dir() || (explicit && d.is_file()));
    dirs.sort();
    dirs.dedup();
    dirs
}

/// `inbox.org`, `Plans.Org` and `TODO.ORG` are all org files.
fn is_org(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("org"))
}

/// Org's archive file names: `archive.org` and `<name>_archive.org`
/// (`.org_archive` files are never read, as only `.org` files are).
fn is_archive(p: &Path) -> bool {
    p.file_stem().is_some_and(|s| {
        let s = s.to_string_lossy().to_lowercase();
        s == "archive" || s.ends_with("_archive")
    })
}

/// A folder named `archive` or `archives`, in any case, below the folder being walked.
pub(super) fn is_archive_dir(e: &walkdir::DirEntry) -> bool {
    e.depth() > 0
        && e.file_type().is_dir()
        && ["archive", "archives"]
            .iter()
            .any(|a| e.file_name().to_string_lossy().eq_ignore_ascii_case(a))
}

/// Every regular `.org` file under the org folders (a folder may also be a single file).
pub fn org(cfg: &Config) -> (Vec<Item>, usize) {
    let mut files = Vec::new();
    for dir in org_dirs(cfg) {
        // Within one folder, a subfolder reached through several symlinks is walked at its
        // shallowest depth so reaching it first at MAX_DEPTH does not hide its children.
        let mut visited: std::collections::HashMap<PathBuf, usize> =
            std::collections::HashMap::new();
        if dir.is_file() {
            files.push(dir);
            continue;
        }
        for entry in WalkDir::new(&dir)
            .max_depth(MAX_DEPTH)
            .follow_links(true)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                // The graph itself can be named logseq too. Only its internal folder holds backups.
                if name == "logseq"
                    && e.file_type().is_dir()
                    && e.path().join("config.edn").is_file()
                {
                    return false;
                }
                if (name.starts_with('.') && e.depth() > 0)
                    || name == "node_modules"
                    || name == "target"
                    || is_archive_dir(e)
                {
                    return false;
                }
                if !e.file_type().is_dir() {
                    return true;
                }
                let real = std::fs::canonicalize(e.path()).unwrap_or_else(|_| e.path().into());
                if visited.get(&real).is_some_and(|&depth| depth <= e.depth()) {
                    return false;
                }
                visited.insert(real, e.depth());
                true
            })
            .flatten()
        {
            let p = entry.path();
            // No file-age cutoff: open tasks stay open however old the file is.
            // Old notes are left out by their own dates in `parse`.
            if entry.file_type().is_file() && is_org(p) && !is_archive(p) {
                files.push(p.to_path_buf());
            }
        }
    }
    files.sort();
    // The same file reached through a symlink is read once.
    let mut seen = HashSet::new();
    files.retain(|f| seen.insert(std::fs::canonicalize(f).unwrap_or_else(|_| f.clone())));
    let mut items = Vec::new();
    let mut read = 0;
    for path in &files {
        let Some(body) = util::read_text(path, MAX_BYTES) else {
            continue;
        };
        read += 1;
        let when = util::mtime(path).unwrap_or_else(Local::now);
        items.extend(parse(&body, "org", &util::tilde(path), when, cfg.days()));
    }
    // Ranking compares every pair of items: keep the strongest ones from huge trees.
    // Ranking drops texts under 12 characters; drop them first so they take no slot.
    items.retain(|i| ideas::redact(&i.text).trim().len() >= 12);
    if items.len() > MAX_ITEMS {
        items.sort_by(|a, b| ideas::base_score(b).total_cmp(&ideas::base_score(a)));
        items.truncate(MAX_ITEMS);
    }
    (items, read)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A date `n` days back, so stamps stay recent whenever the tests run.
    fn ago(n: i64) -> String {
        (Local::now() - chrono::Duration::days(n))
            .format("%Y-%m-%d")
            .to_string()
    }

    /// Fill `{D1}` (yesterday) and `{D9}` (nine days ago) into a fixture.
    fn dated(s: &str) -> String {
        s.replace("{D1}", &ago(1)).replace("{D9}", &ago(9))
    }

    const GTD: &str = "#+TODO: INBOX(i) NEXT(n) WAIT(w) LATER(l) SOMEDAY(s) REF(r) ACTIVE(a) | DONE(d) ARCH(x) TRASH(t) CANCELLED(c)
* Inbox
:PROPERTIES:
:CATEGORY: container
:END:
** INBOX Review the plugin API draft and add comments
:PROPERTIES:
:ID: 1
:END:
Asked for a review
[{D1} Wed]
** DONE Ship the old thing that is finished
* Someday
** SOMEDAY Build a menu bar app for agent budgets :@computer:
** DONE Finished project
*** NEXT child of a done project is skipped
* Reference
** REF Notes on the sync service and how clients read state
Sync service publishes versions; clients poll every minute and cache locally.
";

    #[test]
    fn custom_keywords_and_states() {
        let kw = keywords(&GTD.lines().collect::<Vec<_>>());
        assert!(kw.open.contains(&"SOMEDAY".to_string()));
        assert!(kw.done.contains(&"TRASH".to_string()));
        let items = parse(&dated(GTD), "org", "gtd.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("INBOX: Review the plugin API"))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("SOMEDAY: Build a menu bar app"))
        );
        assert!(texts.iter().any(|t| t.contains(":@computer:")));
        assert!(!texts.iter().any(|t| t.contains("old thing")));
        assert!(!texts.iter().any(|t| t.contains("child of a done")));
        assert!(!texts.iter().any(|t| t.starts_with("Inbox")));
        let reference = items
            .iter()
            .find(|i| i.text.contains("Sync service"))
            .unwrap();
        assert!(reference.weight < 3.0);
        let inbox = items.iter().find(|i| i.text.contains("INBOX")).unwrap();
        assert_eq!(inbox.when.date_naive().to_string(), ago(1));
        assert_eq!(inbox.location, "gtd.org:6");
    }

    #[test]
    fn default_keywords_notes_and_checkboxes() {
        let body = "#+title: Weekly notes
Some prose before the first heading that is long enough to count as a note.
* Thoughts on the deploy pipeline
We keep hitting flaky canaries; maybe we should build a retry dashboard.
- [ ] write the canary retry script
- [X] already done box that is long
#+begin_src sh
- [ ] not a box in code
#+end_src
* TODO Upgrade the cluster to the new kernel
* DONE Old thing
* Short
";
        let items = parse(body, "org", "w.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert!(texts[0].starts_with("Weekly notes Some prose"));
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with("Thoughts on the deploy pipeline We keep"))
        );
        assert!(texts.iter().any(|t| t.contains("canary retry script")));
        assert!(
            texts
                .iter()
                .any(|t| t == &"TODO: Upgrade the cluster to the new kernel")
        );
        assert!(!texts.iter().any(|t| t.contains("not a box")));
        assert!(!texts.iter().any(|t| t.contains("already done")));
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn plain_list_under_ideas_yields_one_idea_per_item() {
        let body = "* Ideas
- a kite designer app for the beach
- a planner for the spring beds
- a weather map for my running routes
";
        assert_eq!(
            texts(body),
            [
                "(under \"Ideas\") a kite designer app for the beach",
                "(under \"Ideas\") a planner for the spring beds",
                "(under \"Ideas\") a weather map for my running routes",
            ]
        );
    }

    #[test]
    fn plain_ideas_use_the_current_heading_and_count_characters() {
        let body = "* Backlog
- café finder
1. garden timer
  for seedlings
- [X] a completed project
- +a discarded project+
** Notes
- a list item that stays in the body of a long enough note
";
        let items = parse(body, "org", "notes.org", Local::now(), 21);
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].text,
            "(under \"Backlog\") garden timer for seedlings"
        );
        assert_eq!(items[0].weight, 2.5);
        assert_eq!(
            items[1].text,
            "(under \"Backlog\") Notes - a list item that stays in the body of a long enough note"
        );
    }

    #[test]
    fn plain_ideas_leave_later_prose_in_the_note() {
        let body = "* Ideas
- Make a garden planner
  for seedlings
  and cuttings
  These notes describe how the garden is laid out today.
";
        assert_eq!(
            texts(body),
            [
                "Ideas These notes describe how the garden is laid out today.",
                "(under \"Ideas\") Make a garden planner for seedlings and cuttings",
            ]
        );
    }

    #[test]
    fn plain_idea_continuations_are_only_read_once() {
        let body = "* Ideas
- Build a garden planner
  Idea: share planting calendars
- Track rainfall
Idea: remind me to water the beds
";
        assert_eq!(
            texts(body),
            [
                "(under \"Ideas\") Build a garden planner Idea: share planting calendars",
                "(under \"Ideas\") Track rainfall",
                "(under \"Ideas\") Idea: remind me to water the beds",
            ]
        );
    }

    #[test]
    fn bare_labels_are_not_plain_ideas() {
        assert!(texts("* Ideas\n+ Open questions:\n- Open questions:\n").is_empty());
    }

    #[test]
    fn logseq_org_keywords_are_read_without_todo_header() {
        let body = "\
* LATER Write the post about moving the blog to Zola
* NOW Fix the broken RSS feed on the blog
* DOING Port the comments to the new theme
* TODO Order the carbon rods for the kite frame
* DONE Renew the domain
* CANCELED Old experiment
";
        let items = parse(body, "org", "blog.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "LATER: Write the post about moving the blog to Zola",
                "NOW: Fix the broken RSS feed on the blog",
                "DOING: Port the comments to the new theme",
                "TODO: Order the carbon rods for the kite frame",
            ]
        );
    }

    #[test]
    fn review_edge_cases() {
        let body = "#+title: Old preamble
[2020-01-01 Wed]
Preamble prose that is long enough to be a note but is dated years ago.
* TODO Review [[https://example.org][design draft]]
* UI
- [ ] Improve keyboard navigation in all menus
* Old design [2020-01-01 Wed]
Enough prose in this old design note to pass the length check easily.
* Notes
:LOGBOOK:
Idea: internal historical task only
:END:
#+begin_src org
,* TODO Example task that must not become an idea
#+end_src
";
        let items = parse(body, "org", "e.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "TODO: Review design draft",
                "(under \"UI\") Improve keyboard navigation in all menus"
            ]
        );
    }

    #[test]
    fn blocks_do_not_set_keywords_or_dates() {
        let body = "#+begin_src org
#+TODO: NEXT | FINISHED
#+end_src
* TODO Implement keyboard navigation
* Old design [2020-01-01 Wed]
Enough prose in this old design note to pass the length check easily.
#+begin_example
[{D1} Wed]
#+end_example
* Notes
Some notes text here that is long enough to be a note snippet.
  * [ ] Improve keyboard navigation in all menus and dialogs
";
        let body = &dated(body);
        let items = parse(body, "org", "b.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "TODO: Implement keyboard navigation",
                "Notes Some notes text here that is long enough to be a note snippet.",
                "(under \"Notes\") Improve keyboard navigation in all menus and dialogs"
            ]
        );
    }

    #[test]
    fn link_bullets_stay_in_notes() {
        let body = "* Useful references
  * [[https://example.org][A detailed reference about keyboard navigation in menus]]
  - [-] Half-done checkbox about the settings dialog layout
";
        let items = parse(body, "org", "l.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Useful references * A detailed reference about keyboard navigation in menus",
                "(under \"Useful references\") Half-done checkbox about the settings dialog layout"
            ]
        );
    }

    #[test]
    fn table_rules_are_skipped_in_notes() {
        let body = "* Pricing for the sync service
| Plan | Price |
|------+-------|
| Free |     0 |
| Pro  |    19 |
Pro covers teams up to five people, with a trial of seven days.
";
        let items = parse(body, "org", "notes.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts.len(), 1);
        assert!(!texts[0].contains("|---"), "{}", texts[0]);
        assert!(texts[0].contains("| Pro | 19 |"), "{}", texts[0]);
    }

    #[test]
    fn blocks_close_only_on_their_own_end_and_settings_may_be_indented() {
        let body = "  #+TODO: NEXT | FINISHED
* FINISHED Completed project
- [ ] Box under a finished project stays out
* NEXT Implement keyboard navigation
* Examples
#+begin_src text
#+end_example
- [ ] Example task must stay hidden
#+end_src
#+BEGIN: clocktable :scope file
- [ ] Generated table line must stay hidden
#+END:
- [ ] Real follow-up after the examples
";
        let items = parse(body, "org", "k.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "NEXT: Implement keyboard navigation",
                "(under \"Examples\") Real follow-up after the examples"
            ]
        );
    }

    fn texts(body: &str) -> Vec<String> {
        parse(body, "org", "t.org", Local::now(), 21)
            .into_iter()
            .map(|i| i.text)
            .collect()
    }

    #[test]
    fn commented_subtrees_are_skipped() {
        let body = "* COMMENT Paused experiments\n** TODO Launch the deprecated checkout\n* TODO [#A] COMMENT Also commented out task\n* TODO Real open task here\n";
        assert_eq!(texts(body), ["TODO: Real open task here"]);
    }

    #[test]
    fn list_item_syntax_and_continuations() {
        let body = "* Tasks\n1. [ ] Regenerate the icons\n-   [ ] Publish the manual\n- [ ]without separator is not a box\n- [@3] [ ] Counter set box item\n- [X] Finish migration\n  Remove the v1 billing service and switch workers to v2.\n- [ ] Write the release notes\n  covering the billing switch\n";
        assert_eq!(
            texts(body),
            [
                "(under \"Tasks\") Regenerate the icons",
                "(under \"Tasks\") Publish the manual",
                "(under \"Tasks\") Counter set box item",
                "(under \"Tasks\") Write the release notes covering the billing switch",
            ]
        );

        let kite = "* Project kite\n- Next steps:\n- Idea: a kite designer app for the beach\n- [ ] Order the carbon rods for the new kite frame\n";
        assert_eq!(
            texts(kite),
            [
                "(under \"Project kite\") Idea: a kite designer app for the beach",
                "(under \"Project kite\") Order the carbon rods for the new kite frame",
            ]
        );
    }

    #[test]
    fn struck_through_checkbox_is_not_an_idea() {
        let body = "* Ideas\n- [ ] +Rewrite the scheduler in Go+\n- [ ] Support C++ and Go+ builds\n- [ ] Add a weekly digest of finished tasks\n";
        assert_eq!(
            texts(body),
            [
                "(under \"Ideas\") Support C++ and Go+ builds",
                "(under \"Ideas\") Add a weekly digest of finished tasks",
            ]
        );
    }

    #[test]
    fn checkbox_planning_lines_keep_dates_without_polluting_text() {
        for planning in ["DEADLINE:", "SCHEDULED:", "CLOSED:"] {
            let body = dated(&format!(
                "* TODO Prepare the release\n[{{D1}} Wed]\n- [ ] Write the release notes\n  {planning} <{{D9}} Tue>\n  covering the billing switch\n  outside the continuation limit\n"
            ));
            let items = parse(&body, "org", "planning.org", Local::now(), 21);
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].when.date_naive().to_string(), ago(1));
            assert_eq!(
                items[1].text,
                "(under \"Prepare the release\") Write the release notes covering the billing switch"
            );
            assert_eq!(items[1].when.date_naive().to_string(), ago(9));
        }
    }

    #[test]
    fn unclosed_block_hides_nothing_and_bom_is_ignored() {
        let body = "\u{feff}#+TODO: NEXT | FINISHED\n* Examples\n#+begin_src text\nnot closed\n* NEXT Rebuild the dependency index\n* FINISHED Retired collector\n** TODO Child of finished\n";
        assert_eq!(texts(body), ["NEXT: Rebuild the dependency index"]);
    }

    #[test]
    fn timestamps_drawers_tags_and_keyword_fallback() {
        let body = "#+TODO: TODO VERIFY |\n* VERIFY Completed deployment\n** TODO Open child of a done one\n* Design :ARCHIVE:bad-tag:\n** TODO Child of a heading with an invalid tag list\n* Release log\n[{D1} Wed] Shipped the importer to staging and tested it.\n[2020-01-01 Wed]--[2020-01-02 Thu]\n:label:extra:\n- [ ] Run this legitimate deployment\n* TODO CI\nAdd a pipeline that builds the release for each architecture.\n* TODO Read [[file:report\\[1\\].pdf][the audit report]] and [[design][phase [2] spec]]\n";
        let body = &dated(body);
        assert_eq!(
            texts(body),
            [
                "(under \"Design :ARCHIVE:bad-tag:\") TODO: Child of a heading with an invalid tag list",
                "Release log Shipped the importer to staging and tested it. :label:extra:",
                "(under \"Release log\") Run this legitimate deployment",
                "TODO: CI Add a pipeline that builds the release for each architecture.",
                "TODO: Read the audit report and phase [2] spec",
            ]
        );
    }

    #[test]
    fn bare_comment_and_fixed_width_lines_are_skipped() {
        let body = "* TODO Answer the mail from the bank about the card\n#\n# check the old thread first\n: curl -s https://example.com/api/v1/status\n:\n";
        assert_eq!(
            texts(body),
            ["TODO: Answer the mail from the bank about the card"]
        );
    }

    #[test]
    fn statistics_cookies_leave_the_title() {
        let body = "* TODO Ship the release checklist generator [1/3]\n- [X] write the spec\n* TODO Build a timer app that tracks pomodoros [50%]\n* TODO [/] Plan the [%] onboarding flow for new teams :work:\n* TODO Rewrite the [draft] migration guide from [[file:notes.org][the notes]]\n** TODO Child task of a [2/5] heading [10%]\n";
        assert_eq!(
            texts(body),
            [
                "TODO: Ship the release checklist generator",
                "TODO: Build a timer app that tracks pomodoros",
                "TODO: Plan the onboarding flow for new teams :work:",
                "TODO: Rewrite the [draft] migration guide from the notes",
                "(under \"Rewrite the [draft] migration guide from the notes\") TODO: Child task of a heading",
            ]
        );
    }

    #[test]
    fn footnote_references_and_definitions_leave_the_text() {
        let body = "* Ideas
- [ ] Add a weekly digest of finished tasks[fn:1]
* TODO Move the sync service to the new host[fn:host]

[fn:1] Only for tasks finished at night.
* TODO Tidy the [fn:a-b_2] docs [fn:c] before release [fn:d].
";
        assert_eq!(
            texts(body),
            [
                "(under \"Ideas\") Add a weekly digest of finished tasks",
                "TODO: Move the sync service to the new host",
                "TODO: Tidy the docs before release."
            ]
        );
    }

    #[test]
    fn timestamps_leave_the_title() {
        let body = "* TODO Call the bank about the card <{D1} Mon 10:00>\n* TODO <{D9} Tue> Renew the domain for the blog\n* TODO Review the [draft] plan [{D1} Wed] from [[file:notes.org][the notes]]\n* TODO Book the venue <{D9} Tue 10:00-12:00> for the offsite\n* TODO Hold the workshop <{D9} Tue>--<{D1} Wed> in the main hall\n* TODO Review [[2020-01-01]] before the migration\n* TODO Read [[file:notes.org][2020-01-01]] before the migration\n";
        assert_eq!(
            texts(&dated(body)),
            [
                "TODO: Call the bank about the card",
                "TODO: Renew the domain for the blog",
                "TODO: Review the [draft] plan from the notes",
                "TODO: Book the venue for the offsite",
                "TODO: Hold the workshop in the main hall",
                "TODO: Review 2020-01-01 before the migration",
                "TODO: Read 2020-01-01 before the migration",
            ]
        );
    }

    #[test]
    fn dates_come_from_real_stamps_and_items() {
        let body = "* A fresh note that links to an old design page\nSee [[2020-01-01-design][the original design]] for the background of this.\n* Checklist\n[{D9} Tue]\n- [ ] First box written on the ninth [{D1} Wed]\n- [ ] Second box without its own stamp\n";
        let body = &dated(body);
        let items = parse(body, "org", "d.org", Local::now(), 3650);
        assert!(items[0].text.contains("original design"));
        let first = items.iter().find(|i| i.text.contains("First box")).unwrap();
        let second = items
            .iter()
            .find(|i| i.text.contains("Second box"))
            .unwrap();
        assert_eq!(first.when.date_naive().to_string(), ago(1));
        // No stamp of its own: the section's newest stamp.
        assert_eq!(second.when.date_naive().to_string(), ago(1));
    }

    #[test]
    fn filetags_archive_labels_and_keyword_case() {
        assert!(
            texts("#+FILETAGS: :work:ARCHIVE:\n* TODO Old archived task from long ago\n")
                .is_empty()
        );
        let body = "#+TODO: Todo Wait Ref | Done\n* Architecture\nNext steps:\n- [ ] Benchmark the parser on large vaults\n* Wait Hear back from the vendor about pricing\n* Ref Vendor contact details and support plan\n";
        let items = parse(body, "org", "c.org", Local::now(), 21);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "(under \"Architecture\") Benchmark the parser on large vaults",
                "Wait: Hear back from the vendor about pricing",
            ]
        );
        assert_eq!(items[1].weight, 2.0);
    }

    #[test]
    fn keyword_sequences_follow_org() {
        let kw = keywords(&["#+TODO: TODO VERIFY |", "#+TODO: NEXT | DONE"]);
        assert_eq!(kw.open, ["TODO", "VERIFY", "NEXT"]);
        assert_eq!(kw.done, ["DONE"]);
        let kw = keywords(&["#+TODO: A B", "#+TODO: C | D"]);
        assert_eq!(kw.open, ["A", "C"]);
        assert_eq!(kw.done, ["B", "D"]);
        assert!(
            texts("* TODO [#27] COMMENT Retired rollout\n** TODO Open child here\n").is_empty()
        );
    }

    #[test]
    fn link_targets_are_not_dates_and_unclosed_blocks_are_linear() {
        let body = "* A fresh design note linking the old one\nFollow-up to [[2020-01-01][the original outage]] where polling overloaded the database.\n";
        assert_eq!(texts(body).len(), 1);
        let many = format!(
            "* Notes\n{}* TODO Still found after many openers\n",
            "#+begin_example\n".repeat(50_000)
        );
        let start = std::time::Instant::now();
        assert_eq!(texts(&many), ["TODO: Still found after many openers"]);
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn archive_file_names() {
        assert!(is_archive(Path::new("a/archive.org")));
        assert!(is_archive(Path::new("a/todo_archive.org")));
        assert!(!is_archive(Path::new("a/unarchived.org")));
        assert!(!is_archive(Path::new("a/archive-migration.org")));
        assert!(is_archive(Path::new("a/ARCHIVE.ORG")));
        assert!(is_archive(Path::new("a/todo_archive.Org")));
    }

    #[test]
    fn org_extensions_ignore_case() {
        for name in ["a.org", "B.ORG", "c.Org", "inbox.ORG", "Plans.Org"] {
            assert!(is_org(Path::new(name)), "{name}");
        }
        for name in ["d.org_archive", "e.org~", "notes.md", "org"] {
            assert!(!is_org(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn logseq_backups_do_not_count_as_notes() {
        let tmp = tempfile::tempdir().unwrap();
        let graph = tmp.path().join("logseq");
        let internal = graph.join("logseq");
        // Joined part by part: the location is compared as text, and on Windows a `/` inside a
        // joined part stays a `/` while the reader's path has `\`.
        let page = graph.join("pages").join("plans.org");
        std::fs::create_dir_all(graph.join("pages")).unwrap();
        std::fs::create_dir_all(internal.join("bak/pages/plans")).unwrap();
        std::fs::create_dir_all(internal.join("version-files/base/pages")).unwrap();
        std::fs::write(internal.join("config.edn"), "").unwrap();
        std::fs::write(
            &page,
            "* TODO Plan the spring trip to the coast with friends\n",
        )
        .unwrap();
        std::fs::copy(&page, internal.join("bak/pages/plans/backup.org")).unwrap();
        std::fs::copy(&page, internal.join("version-files/base/pages/plans.org")).unwrap();

        let mut cfg = Config::default();
        cfg.sources.org.push(graph.display().to_string());
        let (items, files) = org(&cfg);
        assert_eq!((items.len(), files), (1, 1));
        assert_eq!(items[0].location, format!("{}:1", util::tilde(&page)));
    }

    #[test]
    fn old_notes_are_dropped_but_tasks_kept() {
        let body = "* An old note with enough prose to count as a note\n[2020-01-01 Wed]\nLots of words in this old note body that is long.\n* TODO old task that still matters\n[2020-01-01 Wed]\n";
        let items = parse(body, "org", "o.org", Local::now(), 21);
        assert_eq!(items.len(), 1);
        assert!(items[0].text.contains("TODO: old task"));
    }

    #[cfg(unix)]
    #[test]
    fn folder_first_reached_at_the_depth_limit_is_rewalked_via_a_shallow_link() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        std::fs::create_dir_all(shared.join("sub")).unwrap();
        std::fs::write(
            shared.join("sub/ideas.org"),
            "* TODO Build a tiny menu bar token meter\n",
        )
        .unwrap();

        let root = tmp.path().join("org_root");
        let deep_parent = root.join("a/b/c/d/e/f/g");
        std::fs::create_dir_all(&deep_parent).unwrap();
        symlink(&shared, deep_parent.join("deep-link")).unwrap();
        symlink(&shared, root.join("z-shared")).unwrap();

        let mut cfg = Config::default();
        cfg.sources.org.push(root.display().to_string());
        let (items, files) = org(&cfg);
        assert_eq!((items.len(), files), (1, 1));
        assert!(items[0].text.contains("Build a tiny menu bar token meter"));
    }
}
