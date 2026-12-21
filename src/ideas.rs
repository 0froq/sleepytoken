use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::OnceLock;

use chrono::{DateTime, Local};
use regex::Regex;
use serde::Serialize;

use crate::sources::Item;
use crate::util;

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: usize,
    pub text: String,
    pub sources: Vec<String>,
    pub locations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_with: Option<String>,
    pub mentions: usize,
    pub last_seen: String,
    #[serde(skip)]
    pub score: f64,
    #[serde(skip)]
    pub when: DateTime<Local>,
}

fn strong() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?i)\b(ideas?|someday|backlog|wishlist|follow[- ]?ups?|todo|next steps?|not done|later|would be (?:cool|nice|great)|we should (?:build|make|add|try|write)|i want to (?:build|make|write|try|learn)|let'?s (?:build|make)|new (?:product|tool|app|project)|side project|could build|fikir|ileride|sonra bak)\b",
        )
        .ok()
    })
    .as_ref()
}

fn medium() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(should|maybe|eventually|explore|research|look into|try out|prototype|experiment)\b")
            .ok()
    })
    .as_ref()
}

pub fn starts_like_idea(line: &str) -> bool {
    marker_label(line) == Some(true)
}

pub fn bare_label(line: &str) -> bool {
    marker_label(line) == Some(false)
}

fn marker_label(line: &str) -> Option<bool> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    let caps = R
        .get_or_init(|| {
            Regex::new(
                r"(?i)^(?:[-*+]\s+|\d+[.)]\s+)?(\*\*|__)?(?:todo|idea|ideas|next|next steps?|later|someday|follow[- ]?ups?|backlog|not done|wishlist|open questions?|fikir)\b\s*(?:\*\*|__)?\s*[:\-–](.*)$",
            )
            .ok()
        })
        .as_ref()
        .and_then(|re| re.captures(line))?;
    let mut rest = caps.get(2).map_or("", |m| m.as_str()).trim_start();
    if let Some(open) = caps.get(1).map(|m| m.as_str()) {
        rest = rest.strip_prefix(open).unwrap_or(rest);
    }
    Some(!rest.trim().is_empty())
}

pub fn idea_heading(heading: &str) -> bool {
    static EXCLUDE: OnceLock<Option<Regex>> = OnceLock::new();
    static NOT_DONE: OnceLock<Option<Regex>> = OnceLock::new();
    static DONE: OnceLock<Option<Regex>> = OnceLock::new();
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    if EXCLUDE
        .get_or_init(|| Regex::new(r"(?i)\b(?:rejected|dropped|discarded|abandoned)\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(heading))
    {
        return false;
    }
    let without_not_done = NOT_DONE
        .get_or_init(|| Regex::new(r"(?i)\bnot\s+done\b").ok())
        .as_ref()
        .map_or(Cow::Borrowed(heading), |re| re.replace_all(heading, ""));
    if DONE
        .get_or_init(|| Regex::new(r"(?i)\bdone\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(&without_not_done))
    {
        return false;
    }
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(ideas?|to[- ]?dos?|next steps?|later|someday|backlog|wishlist|follow[- ]?ups?|not done|open questions?|roadmap|plans?|fikir(?:ler)?|yap[ıiİ]lacaklar)\b")
            .ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(heading))
}

pub fn marker_weight(text: &str) -> f64 {
    let s = strong().map_or(0, |r| r.find_iter(text).count()) as f64;
    let m = medium().map_or(0, |r| r.find_iter(text).count()) as f64;
    (s * 2.0 + m * 0.75).min(4.0)
}

pub fn redact(text: &str) -> String {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    let patterns = R.get_or_init(|| {
        [
            // Not after a letter or digit (`risk-`, `desk-`); the character before is kept
            // through `${1}` below, since the regex crate has no lookbehind.
            r"(^|[^A-Za-z0-9])sk-[A-Za-z0-9_\-]{16,}",
            r"(?:ghp|gho|ghu|ghs|github_pat)_[A-Za-z0-9_]{20,}",
            r"xox[abprs]-[A-Za-z0-9\-]{10,}",
            // AWS access keys: long-term (AKIA) and temporary STS (ASIA).
            r"A(?:KI|SI)A[0-9A-Z]{16}",
            // Stripe secret and restricted keys, GitLab personal access tokens, Hugging Face tokens.
            r"(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}",
            r"glpat-[A-Za-z0-9_\-]{20,}",
            r"hf_[A-Za-z0-9]{30,}",
            r"AIza[0-9A-Za-z_\-]{30,}",
            r"(?i)bearer\s+[A-Za-z0-9._\-]{16,}",
            // A secret after its key name: `password: ...`, `SECRET_KEY=...`, and in JSON or
            // a dict, `"password": "..."`. A quoted value is hidden up to its closing quote,
            // spaces and escaped quotes like `\"` included. `primary_key` and `foreign_key` are not secrets, so the names
            // ending in `key` are listed one by one.
            r#"(?i)["']?(?:password|passwd|passphrase|secret[_-]?key|private[_-]?key|secret|token|api[_-]?key)["']?\s*[:=]\s*(?:"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|\S+)"#,
            // `pwd` and `pass` are short, so they count only as a whole name or after `_` or `-`
            // (`MYSQL_PWD`, `DB_PASS`), not inside `bypass` or `compass`. The whole name goes
            // with the value, prefix included (`MYSQL_`). Only the character before it and the
            // dashes of a flag (`--pass=x`) are kept, through `${1}`, as `--password=x` is.
            r#"(?i)((?:^|[^A-Za-z0-9_\-])-{0,2})["']?(?:[A-Za-z0-9]+[_-])*(?:pwd|pass)["']?\s*[:=]\s*(?:"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|\S+)"#,
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    });
    // A long run of key-like characters is a token only with a digit in it:
    // `src/components/dashboard/RevenueChartWidget.tsx` and long kebab-case
    // names are words, while keys, base64 and commit hashes carry digits.
    static LONG: OnceLock<Option<Regex>> = OnceLock::new();
    let long = LONG.get_or_init(|| Regex::new(r"[A-Za-z0-9+/=_\-]{40,}").ok());
    // The password in a URL, `scheme://user:password@host`: the rest of the URL stays, so
    // `postgres://app:hunter2@localhost:5432/app` still says which database it is. As in a
    // browser, the password runs to the last `@` before the host, so `ab@cd` is hidden whole.
    static URL_PASSWORD: OnceLock<Option<Regex>> = OnceLock::new();
    let url_password = URL_PASSWORD
        .get_or_init(|| Regex::new(r"(?i)\b([a-z][a-z0-9+.\-]*://[^\s:/@?#]*:)[^\s/?#]*@").ok());
    let mut out = match url_password {
        Some(re) => re.replace_all(text, "${1}[redacted]@").into_owned(),
        None => text.to_string(),
    };
    // The value of `Authorization: Basic ...` is base64 of `user:password`. It is short, so no
    // pattern above catches it. Only the header form is matched, so `Basic authentication` stays.
    static BASIC_AUTH: OnceLock<Option<Regex>> = OnceLock::new();
    let basic_auth = BASIC_AUTH
        .get_or_init(|| Regex::new(r"(?i)(authorization:\s*basic\s+)[A-Za-z0-9+/=._\-]+").ok());
    if let Some(re) = basic_auth {
        out = re.replace_all(&out, "${1}[redacted]").into_owned();
    }
    // The `user:password` given to curl with `-u` or `--user`, with a space or `=`:
    // `curl -u admin:[redacted] http://...` keeps the user. Only in a curl command, so
    // `docker run -u 1000:1000` and `sort -u` stay, and only with a `:`, as `-u admin` alone
    // has curl ask for the password. The value is one shell word: unquoted, with `\` escaping
    // the next character as in `two\ words`, `"..."` with `\"` inside, `'...'`, or those side by
    // side, like `admin:'two words'`; an unquoted `;` or `|` ends it. A command after `;`, `|`,
    // `&&` or `||` is not curl's: see `command_start`.
    static CURL_USER: OnceLock<Option<Regex>> = OnceLock::new();
    let curl_user = CURL_USER.get_or_init(|| {
        Regex::new(
            r#"(^|\s)(-u|--user)(\s+|=)((?:"(?:[^"\\\n]|\\.)*"|'[^'\n]*'|\\[^\n]|[^\s"';|\\]+)+)"#,
        )
        .ok()
    });
    if let Some(re) = curl_user {
        let before = out.clone();
        out = re
            .replace_all(&before, |c: &regex::Captures| {
                let start = c.get(0).map_or(0, |m| m.start());
                let command = &before[command_start(&before[..start])..start];
                let in_curl = command
                    .split(|ch: char| !ch.is_ascii_alphanumeric())
                    .any(|word| word.eq_ignore_ascii_case("curl"));
                match hide_curl_password(&c[4]) {
                    Some(value) if in_curl => format!("{}{}{}{value}", &c[1], &c[2], &c[3]),
                    _ => c[0].to_string(),
                }
            })
            .into_owned();
    }
    for re in patterns {
        // Only the `sk-` and `pwd`/`pass` patterns have a group; for the others `${1}` is empty.
        out = re.replace_all(&out, "${1}[redacted]").into_owned();
    }
    // An email address. `logo@2x.png` is an image at twice the size, not an address: what
    // follows the `@` is a scale like `2x` or `1.5x`, then an image extension. `me@2x.io` is
    // still an address.
    static EMAIL: OnceLock<Option<Regex>> = OnceLock::new();
    let email =
        EMAIL.get_or_init(|| Regex::new(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)*\.[A-Za-z]{2,}").ok());
    static SCALE: OnceLock<Option<Regex>> = OnceLock::new();
    let scale = SCALE.get_or_init(|| {
        Regex::new(
            r"(?i)@[0-9]+(?:\.[0-9]+)?x\.(?:png|jpe?g|webp|gif|svg|avif|heic|ico|bmp|tiff?)$",
        )
        .ok()
    });
    if let Some(email) = email {
        let before = out.clone();
        out = email
            .replace_all(&before, |c: &regex::Captures| {
                let start = c.get(0).map_or(0, |m| m.start());
                // `git@github.com` in `ssh://git@github.com/acme/web` is the user of a URL
                // with no password, not an address. `git` is also the fixed SSH user of
                // GitHub, GitLab and Bitbucket, so `git@github.com:acme/site.git` is a remote.
                // The pattern's local part leaves out symbols an address can hold, so in
                // `o'git@example.com` the match starts at `git@`: that one is still an address.
                // A symbol only joins the local part when an address character comes before it,
                // so a quoted `'git@github.com:acme/site.git'` stays a remote.
                let local = |ch: char| ch.is_alphanumeric() || "!#$%&'*+/=?^_`{|}~.-".contains(ch);
                let mut prev = before[..start].chars().rev();
                let extends_local_part =
                    prev.next().is_some_and(local) && prev.next().is_some_and(local);
                if scale.as_ref().is_some_and(|re| re.is_match(&c[0]))
                    || before[..start].ends_with("://")
                    || (c[0].starts_with("git@") && !extends_local_part)
                {
                    c[0].to_string()
                } else {
                    "[redacted]".to_string()
                }
            })
            .into_owned();
    }
    if let Some(long) = long {
        out = long
            .replace_all(&out, |c: &regex::Captures| {
                if c[0].bytes().any(|b| b.is_ascii_digit()) {
                    "[redacted]".to_string()
                } else {
                    c[0].to_string()
                }
            })
            .into_owned();
    }
    out
}

/// Where the shell command at the end of `text` starts: after the last `;`, `|`, `||`, `&&` or
/// line break outside quotes, or a lone `&` with spaces around it. The `&` in a URL's `?a=1&b=2`
/// does not end a command, nor does an escaped `\;` or `\|`. A quote with no closing quote on its line is not a quote, and
/// an apostrophe like the ones in `Don't use curl; it's ...` does not start one.
fn command_start(text: &str) -> usize {
    let bytes = text.as_bytes();
    // Whether the quote at `i` starts a quoted part: it closes on the same line.
    let opens = |i: usize| {
        let q = bytes[i];
        (q == b'"' || !is_contraction(text, i))
            && text[i + 1..]
                .find([q as char, '\n'])
                .is_some_and(|j| bytes[i + 1 + j] == q)
    };
    let mut start = 0;
    let mut quote = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(b'"') if b == b'\\' => i += 1,
            Some(q) if b == q => quote = None,
            Some(_) if b == b'\n' => {
                quote = None;
                start = i + 1;
            }
            Some(_) => {}
            None => match b {
                b'\\' => i += 1,
                b'"' | b'\'' if opens(i) => quote = Some(b),
                b';' | b'|' | b'\n' => start = i + 1,
                b'&' if bytes.get(i + 1) == Some(&b'&') => {
                    i += 1;
                    start = i + 1;
                }
                b'&' if text[..i].ends_with([' ', '\t'])
                    && text[i + 1..].starts_with([' ', '\t']) =>
                {
                    start = i + 1;
                }
                _ => {}
            },
        }
        i += 1;
    }
    start
}

/// Whether the `'` at `i` sits between a letter and an English contraction ending, as in
/// `don't`, `it's`, `I'm`, `we'll`, `you're`, `I've` or `I'd`.
fn is_contraction(text: &str, i: usize) -> bool {
    let after = &text[i + 1..];
    text[..i]
        .chars()
        .next_back()
        .is_some_and(char::is_alphabetic)
        && ["t", "s", "d", "m", "ll", "re", "ve"].iter().any(|end| {
            after
                .get(..end.len())
                .is_some_and(|a| a.eq_ignore_ascii_case(end))
                && !after[end.len()..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric)
        })
}

/// The `user:password` shell word given to curl, with everything after the first `:` hidden
/// and a quote that `:` was in closed again: `admin:[redacted]`, `"admin:[redacted]"`. `None`
/// with no `:` or an empty password after it, like `admin:` or `admin:''`, as curl then asks
/// for the password.
fn hide_curl_password(word: &str) -> Option<String> {
    let bytes = word.as_bytes();
    let mut quote = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            // In double quotes a backslash only escapes these; `\:` keeps both characters.
            Some(b'"')
                if b == b'\\' && matches!(bytes.get(i + 1), Some(b'"' | b'\\' | b'$' | b'`')) =>
            {
                i += 1
            }
            Some(q) if b == q => quote = None,
            // Unquoted, `\:` is still a `:`; any other escaped character, like a quote, is text.
            None if b == b'\\' && bytes.get(i + 1) != Some(&b':') => i += 1,
            None if b == b'"' || b == b'\'' => quote = Some(b),
            _ if b == b':' => {
                let close = quote.map_or(String::new(), |q| char::from(q).to_string());
                return has_text(&bytes[i + 1..], quote)
                    .then(|| format!("{}[redacted]{close}", &word[..=i]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Whether the rest of a shell word, read from inside `quote`, holds anything besides quotes.
fn has_text(rest: &[u8], mut quote: Option<u8>) -> bool {
    for &b in rest {
        match quote {
            Some(q) if b == q => quote = None,
            None if b == b'"' || b == b'\'' => quote = Some(b),
            _ => return true,
        }
    }
    false
}

/// Common words that say nothing about what an idea is: `Write tests for the parser` and
/// `Write tests for the exporter` are told apart by `parser` and `exporter`, not `for` and `the`.
const FILLER_WORDS: &[&str] = &[
    "and", "are", "but", "for", "from", "into", "its", "onto", "our", "than", "that", "the",
    "their", "then", "these", "this", "those", "was", "were", "with", "your",
];

fn has_digit(word: &str) -> bool {
    word.chars().any(|c| c.is_ascii_digit())
}

/// `text` without the `(under "Heading") ` that the notes sources put before a task. Every
/// task under one heading carries the same words there, so leaving them in would make two
/// different tasks under `# Ideas` look alike.
fn without_context(text: &str) -> &str {
    text.strip_prefix("(under \"")
        .and_then(|rest| rest.find("\") ").map(|end| &rest[end + 3..]))
        .unwrap_or(text)
}

/// The words of `text` that tell one idea from another, lowercased. A short word is kept
/// when it has a digit in it, like `20` or `v2`: `Node 20` and `Node 22` are two tasks.
fn words(text: &str) -> HashSet<String> {
    without_context(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2 || has_digit(w))
        .map(str::to_lowercase)
        .filter(|w| !FILLER_WORDS.contains(&w.as_str()))
        .collect()
}

fn similar(a: &HashSet<String>, b: &HashSet<String>) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    // Two texts that both name versions or numbers, and no number in common, are about
    // different things however many other words they share.
    let numbers = |set: &HashSet<String>| set.iter().filter(|w| has_digit(w)).count();
    if numbers(a) > 0 && numbers(b) > 0 && !a.iter().any(|w| has_digit(w) && b.contains(w)) {
        return false;
    }
    let inter = a.intersection(b).count() as f64;
    let small = a.len().min(b.len()) as f64;
    let union = a.union(b).count() as f64;
    inter / union >= 0.55 || (small >= 6.0 && inter / small >= 0.8)
}

fn recency(when: DateTime<Local>) -> f64 {
    let age = util::age_days(when);
    (0.5f64).powf(age / 14.0).max(0.15)
}

/// An item's score before merging: its weight, faded by age.
pub fn base_score(item: &Item) -> f64 {
    item.weight * recency(item.when)
}

fn merge(c: &mut Candidate, ended_when: &mut Option<DateTime<Local>>, item: Item, base: f64) {
    c.mentions += 1;
    c.score += base * 0.6 + 0.75;
    if !c.sources.contains(&item.source) {
        c.sources.push(item.source);
    }
    if c.locations.len() < 4 && !c.locations.contains(&item.location) {
        c.locations.push(item.location);
    }
    if item.when > c.when {
        c.when = item.when;
    }
    if c.repo.is_none() {
        c.repo = item.repo;
    }
    if let Some(ending) = item.ended_with
        && ended_when.is_none_or(|when| item.when > when)
    {
        c.ended_with = Some(redact(&ending));
        *ended_when = Some(item.when);
    }
}

pub fn rank(items: Vec<Item>, limit: usize, done: &[String]) -> Vec<Candidate> {
    let done_sets: Vec<(String, HashSet<String>)> = done
        .iter()
        .map(|d| (d.trim().to_lowercase(), words(d)))
        .filter(|(raw, set)| !raw.is_empty() && !set.is_empty())
        .collect();
    let already_done = |text: &str, set: &HashSet<String>| -> bool {
        let lower = text.to_lowercase();
        done_sets.iter().any(|(raw, dset)| {
            similar(set, dset) || (raw.len() >= 12 && lower.contains(raw.as_str()))
        })
    };
    let mut groups: Vec<(HashSet<String>, Candidate, Option<DateTime<Local>>)> = Vec::new();
    for item in items {
        let text = redact(&item.text);
        if text.trim().len() < 12 {
            continue;
        }
        let set = words(&text);
        if already_done(&text, &set) {
            continue;
        }
        let base = base_score(&item);
        if let Some((_, c, ended_when)) = groups.iter_mut().find(|(w, _, _)| similar(w, &set)) {
            merge(c, ended_when, item, base);
            continue;
        }
        let ended_when = item.ended_with.as_ref().map(|_| item.when);
        groups.push((
            set,
            Candidate {
                id: 0,
                text,
                sources: vec![item.source],
                locations: vec![item.location],
                repo: item.repo,
                ended_with: item.ended_with.map(|t| redact(&t)),
                mentions: 1,
                last_seen: String::new(),
                score: base,
                when: item.when,
            },
            ended_when,
        ));
    }
    let mut out: Vec<Candidate> = groups.into_iter().map(|(_, c, _)| c).collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(limit);
    for (i, c) in out.iter_mut().enumerate() {
        c.id = i + 1;
        c.last_seen = c.when.format("%Y-%m-%d").to_string();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn item(text: &str, source: &str, weight: f64, days_ago: i64) -> Item {
        Item {
            source: source.into(),
            location: format!("{source}.md"),
            text: text.into(),
            when: Local::now() - Duration::days(days_ago),
            repo: None,
            weight,
            ended_with: None,
        }
    }

    #[test]
    fn markers() {
        assert!(marker_weight("Idea: a menu bar app for tokens") >= 2.0);
        assert!(marker_weight("we should build a grok adapter later") >= 4.0);
        assert_eq!(marker_weight("fix the failing build"), 0.0);
    }

    #[test]
    fn idea_prefixes_and_headings() {
        assert!(starts_like_idea("Idea: a menu bar app"));
        assert!(starts_like_idea("- **TODO:** add grok"));
        assert!(starts_like_idea("+ TODO: add grok"));
        assert!(starts_like_idea("1. Idea: a menu bar app"));
        assert!(starts_like_idea("2) Idea: a menu bar app"));
        assert!(starts_like_idea("Next steps - ship it"));
        assert!(!starts_like_idea("Next steps:"));
        assert!(!starts_like_idea("**TODO:**"));
        assert!(!starts_like_idea("Traces are examined later with the CLI:"));
        assert!(idea_heading("Next steps"));
        assert!(!idea_heading("Breaking Changes"));
        for heading in ["TODO", "TODOs", "To-do", "To-Do", "To-dos", "To do"] {
            assert!(idea_heading(heading), "{heading} is not an idea heading");
        }
        assert!(!idea_heading("Todoist export"));
        assert!(!idea_heading("Rejected ideas"));
        assert!(!idea_heading("Dropped ideas"));
        assert!(!idea_heading("Done"));
        assert!(idea_heading("Not done"));
        for tr in ["Fikir", "Fikirler", "Yapılacaklar", "YAPILACAKLAR"] {
            assert!(idea_heading(tr), "{tr} should be an idea heading");
        }
        assert!(!idea_heading("Fikirlerim"));
    }

    #[test]
    fn redacts_secrets() {
        let t =
            redact("use sk-abcdefghijklmnopqrstuv and mail me at a.b@example.com, token=xyz123");
        assert!(!t.contains("sk-abc"));
        assert!(!t.contains("example.com"));
        assert!(!t.contains("xyz123"));
        assert_eq!(redact("upgrade to react@18.3.1"), "upgrade to react@18.3.1");
        assert_eq!(
            redact("Move MYSQL_PWD=hunter2 out of the deploy script into the vault"),
            "Move [redacted] out of the deploy script into the vault"
        );
        assert_eq!(
            redact("Move DB_PASS=hunter2 out of the compose file into the vault"),
            "Move [redacted] out of the compose file into the vault"
        );
        assert_eq!(
            redact("Set the backup passphrase: tr0ub4dor in the new restic repo"),
            "Set the backup [redacted] in the new restic repo"
        );
        for (text, want) in [
            (r#"{"db_pass": "x y"}"#, "{[redacted]}"),
            (r#"{"MYSQL_PWD":"s3"}"#, "{[redacted]}"),
            ("PASS=x", "[redacted]"),
            ("DB_PASS = abc", "[redacted]"),
            ("run --pass=hunter2 now", "run --[redacted] now"),
            ("run -pass=hunter2 now", "run -[redacted] now"),
            ("run --password=hunter2 now", "run --[redacted] now"),
        ] {
            assert_eq!(redact(text), want, "{text}");
        }
        for kept in ["bypass = true", "compass: north", "passport: valid"] {
            assert_eq!(redact(kept), kept);
        }
    }

    #[test]
    fn redacts_quoted_secrets_whole() {
        for (text, secret) in [
            (
                r#"Remove "password": "hunter2" from the staging seed file"#,
                "hunter2",
            ),
            (
                r#"Move password = "correct horse battery staple" into the vault"#,
                "horse battery staple",
            ),
            (
                "Set 'api_key': 'abc def ghi' in the test config",
                "abc def ghi",
            ),
            (
                "Rotate the db user, password: hunter2hunter2 leaked in chat",
                "hunter2",
            ),
        ] {
            let out = redact(text);
            assert!(!out.contains(secret), "{secret} survived: {out}");
        }
        assert_eq!(
            redact(r#"Move password = "correct horse battery staple" into the vault"#),
            "Move [redacted] into the vault"
        );
        assert_eq!(
            redact(r#"Drop {"password":"hunter2","user":"app"} from the seed"#),
            r#"Drop {[redacted],"user":"app"} from the seed"#
        );
        // An escaped quote does not end the value.
        assert_eq!(
            redact(r#"Seed password="ab\"cd ef" then restart"#),
            "Seed [redacted] then restart"
        );
        assert_eq!(
            redact(r"Seed token='ab\'cd ef' then restart"),
            "Seed [redacted] then restart"
        );
    }

    #[test]
    fn redacts_secret_and_private_keys_but_not_table_keys() {
        assert_eq!(
            redact(concat!(
                "Move SECRET_",
                "KEY=",
                "Zq7pL2xV",
                "w9TnR4bK",
                " into the vault for the staging app"
            )),
            "Move [redacted] into the vault for the staging app"
        );
        assert_eq!(
            redact(concat!(
                "Rotate PRIVATE_",
                "KEY: ",
                "9fK2mQ7x",
                "Lp3RtW8v",
                " before the audit"
            )),
            "Rotate [redacted] before the audit"
        );
        assert_eq!(
            redact(concat!(
                "Rotate private-",
                "key=",
                "9fK2mQ7x",
                "Lp3RtW8v",
                " before the audit"
            )),
            "Rotate [redacted] before the audit"
        );
        for text in [
            "Add a foreign_key: user_id column",
            "Set primary_key: id on the orders table",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn redacts_the_password_in_a_url() {
        assert_eq!(
            redact("Run the migration test against postgres://app:hunter2@localhost:5432/app"),
            "Run the migration test against postgres://app:[redacted]@localhost:5432/app"
        );
        assert_eq!(
            redact("Point the cache worker at redis://:s3cretpw@127.0.0.1:6379/0 for the load run"),
            "Point the cache worker at redis://:[redacted]@127.0.0.1:6379/0 for the load run"
        );
        // An `@` in the password: the host is after the last one.
        assert_eq!(
            redact("Run it against postgres://app:ab@cd:ef@localhost:5432/db today"),
            "Run it against postgres://app:[redacted]@localhost:5432/db today"
        );
        for text in [
            "Mirror https://github.com/acme/web to the backup host",
            "Clone ssh://git@github.com/acme/web into the sandbox",
            "Open http://localhost:8080/admin after the build",
            "Open http://localhost:8080?next=home@top after the build",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn redacts_the_password_given_to_curl() {
        for (text, want) in [
            (
                "Add a health check with curl -u admin:hunter2 http://localhost:8080/health",
                "Add a health check with curl -u admin:[redacted] http://localhost:8080/health",
            ),
            (
                "Check the registry with curl --user ci:s3cretpw https://registry.example.com/v2/",
                "Check the registry with curl --user ci:[redacted] https://registry.example.com/v2/",
            ),
            (
                "curl --user=ci:s3cretpw https://registry.example.com/v2/",
                "curl --user=ci:[redacted] https://registry.example.com/v2/",
            ),
            (
                "curl -s -u 'admin:hunter two' https://api.example.com/",
                "curl -s -u 'admin:[redacted]' https://api.example.com/",
            ),
            (
                r#"curl "https://api.example.com/?a=1&b=2" -u admin:hunter2"#,
                r#"curl "https://api.example.com/?a=1&b=2" -u admin:[redacted]"#,
            ),
            (
                r#"curl.exe -u "admin:hunter2" https://api.example.com/"#,
                r#"curl.exe -u "admin:[redacted]" https://api.example.com/"#,
            ),
            // An escaped quote inside double quotes is part of the password.
            (
                r#"curl -u "admin:pa\"ss" https://x/"#,
                r#"curl -u "admin:[redacted]" https://x/"#,
            ),
            (
                r#"curl --user="admin:pa\"ss" https://x/"#,
                r#"curl --user="admin:[redacted]" https://x/"#,
            ),
            // One shell word made of unquoted and quoted parts: all of it after the `:` goes.
            (
                "curl -u admin:'two words' https://x/",
                "curl -u admin:[redacted] https://x/",
            ),
            // A separator after the password stays, and one inside quotes does not end curl.
            (
                "curl -u admin:pw; echo ready",
                "curl -u admin:[redacted]; echo ready",
            ),
            (
                "curl -d 'a;b|c' -u admin:pw https://x/",
                "curl -d 'a;b|c' -u admin:[redacted] https://x/",
            ),
            // An unquoted backslash escapes the next character, so `\ ` is in the word and
            // `\;` or `\|` does not end the command.
            (
                r"curl -u admin:'two'\ words https://x/",
                "curl -u admin:[redacted] https://x/",
            ),
            (
                r"curl -u 'admin:'\ pw https://x/",
                "curl -u 'admin:[redacted]' https://x/",
            ),
            (
                r"curl -u admin\:pw https://x/",
                r"curl -u admin\:[redacted] https://x/",
            ),
            (
                r"curl -H a\;b -u admin:pw https://x/",
                r"curl -H a\;b -u admin:[redacted] https://x/",
            ),
            (
                r"curl -H a\|b -u admin:pw https://x/",
                r"curl -H a\|b -u admin:[redacted] https://x/",
            ),
            // In double quotes `\:` is a backslash and the `:`, which still splits.
            (
                r#"curl -u "admin\:pw" https://x/"#,
                r#"curl -u "admin\:[redacted]" https://x/"#,
            ),
            (
                "curl -u admin:''pw https://x/",
                "curl -u admin:[redacted] https://x/",
            ),
            // An apostrophe does not pair with a real quote and hide the `;` inside it.
            (
                "Note it's curl -H 'a;b' -u admin:pw https://x/",
                "Note it's curl -H 'a;b' -u admin:[redacted] https://x/",
            ),
        ] {
            assert_eq!(redact(text), want, "{text}");
        }
        for text in [
            "Add a health check with curl -u admin http://localhost:8080/health",
            "Dedupe the list with sort -u file before the import",
            "Run docker run -u 1000:1000 alpine to check the owner",
            "curl https://example.com/ | sort -u a:b",
            // `&&` and `||` end the curl command too.
            "curl https://example.com/ && docker run -u 1000:1000 alpine",
            "curl https://example.com/ || docker run -u 1000:1000 alpine",
            "curl https://example.com/ & docker run -u 1000:1000 alpine",
            "Don't curl https://example.com/ && docker run -u 1000:1000 alpine",
            // An empty quoted password has curl ask for it.
            "curl -u admin:'' https://x/",
            // `\\` is one backslash, so the `;` after it ends the command.
            r"curl -H a\\;echo -u admin:pw",
            // The apostrophes in `Don't` and `it's` are not quotes.
            "Don't use curl; it's better to run docker run -u 1000:1000 alpine",
            "Don't use curl; it's 'better' to run docker run -u 1000:1000 alpine",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn long_names_without_digits_are_not_secrets() {
        for text in [
            "Refactor src/components/dashboard/RevenueChartWidget.tsx to hooks",
            "rename docs/this-is-a-very-long-kebab-case-file-name.md",
            "split handle_incoming_webhook_delivery_and_retry_queue into two",
            "Add a risk-assessment-checklist page to the onboarding docs",
            "Book the desk-reservation-system demo with the office team",
        ] {
            assert_eq!(redact(text), text);
        }
        for secret in [
            "3f2a9c1d8e7b6a5f4e3d2c1b0a9f8e7d6c5b4a39",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        ] {
            assert_eq!(redact(&format!("x {secret} y")), "x [redacted] y");
        }
        // A key right after non-ASCII text is still a key.
        assert_eq!(
            redact("使用sk-a1b2c3d4e5f6g7h8 for testing"),
            "使用[redacted] for testing"
        );
        // And right after `_`, which `\b` treats as a word character.
        assert_eq!(redact("x _sk-abcdefghijklmnopqrstuv_ y"), "x _[redacted] y");
    }

    #[test]
    fn every_redaction_pattern_hides_its_secret() {
        for secret in [
            "sk-abcdefghijklmnopqrstuv",
            "ghp_abcdefghijklmnopqrstuvwxyz",
            "xoxb-1234567890abc",
            // Built from two halves, so secret scanners run on this file find no key in it.
            concat!("AKIA", "ABCDEFGHIJKLMNOP"),
            concat!("ASIA", "ABCDEFGHIJKLMNOP"),
            concat!("sk_live_", "abcdefghijklmnop1234"),
            concat!("rk_test_", "abcdefghijklmnop1234"),
            concat!("glpat-", "abcdefghij1234567890"),
            concat!("hf_", "abcdefghijklmnopqrstuvwxyz123456"),
            "AIzaabcdefghijklmnopqrstuvwxyz0123456",
            "Bearer abcdefghijklmnopqrstuv",
            concat!("Authorization: Basic ", "YWRtaW46", "aHVudGVyMg=="),
            "password: hunter2hunter2",
            concat!("SECRET_", "KEY=", "Zq7pL2xV", "w9TnR4bK"),
            concat!("PRIVATE_", "KEY: ", "9fK2mQ7x", "Lp3RtW8v"),
            "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlq",
            "a.b@example.com",
        ] {
            let out = redact(&format!("x {secret} y"));
            assert!(!out.contains(secret), "{secret} survived: {out}");
        }
        assert_eq!(
            redact("Add Basic authentication to the admin page"),
            "Add Basic authentication to the admin page"
        );
    }

    #[test]
    fn git_ssh_remotes_are_not_emails() {
        for remote in [
            "git@github.com:acme/site.git",
            "git@gitlab.com:group/app.git",
            "'git@github.com:acme/site.git'",
            "(git@github.com:acme/site.git)",
        ] {
            let text = format!("Point the build box at {remote} instead of the old mirror");
            assert_eq!(redact(&text), text, "{remote}");
        }
        for email in [
            "team@example.com",
            "a.b@example.com",
            "legit@example.com",
            // The match starts at `git@`, after a character the pattern leaves out.
            "o'git@example.com",
            "x%git@example.com",
            "a!git@example.com",
            "a#git@example.com",
        ] {
            let out = redact(&format!(
                "Mail the beta list at {email} about the new build"
            ));
            assert!(!out.contains(email), "{email} survived: {out}");
        }
    }

    #[test]
    fn image_names_at_a_scale_are_not_emails() {
        for name in ["logo@2x.png", "icon@3x.webp", "hero@1.5x.jpg"] {
            let text = format!("Export {name} for the landing page");
            assert_eq!(redact(&text), text, "{name}");
        }
        for email in [
            "kaan@example.com",
            "a.b@2xfactor.io",
            "me@x2.dev",
            "me@2x.io",
        ] {
            let out = redact(&format!("write to {email} later"));
            assert!(!out.contains(email), "{email} survived: {out}");
        }
    }

    #[test]
    fn merges_repeats_and_prefers_recent() {
        let items = vec![
            item(
                "build a grok adapter for the overnight runner",
                "claude session",
                2.0,
                1,
            ),
            item(
                "Idea: grok adapter for the overnight runner",
                "markdown",
                2.0,
                3,
            ),
            item(
                "old idea about a pottery website someday",
                "markdown",
                2.0,
                90,
            ),
            item(
                "research usage limits of every coding agent",
                "codex session",
                2.0,
                2,
            ),
        ];
        let ranked = rank(items, 10, &[]);
        assert_eq!(ranked.len(), 3);
        assert!(ranked[0].text.contains("grok"));
        assert_eq!(ranked[0].mentions, 2);
        assert_eq!(ranked[0].sources, ["claude session", "markdown"]);
        assert!(ranked[2].text.contains("pottery"));
        assert_eq!(ranked[0].id, 1);
    }

    #[test]
    fn keeps_ideas_apart_that_share_only_filler_words() {
        let items = vec![
            item("Write tests for the parser", "markdown", 1.0, 1),
            item("Write tests for the exporter", "markdown", 1.0, 1),
        ];
        let ranked = rank(items, 10, &[]);
        let texts: Vec<&str> = ranked.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts.len(), 2, "expected two ideas, got {texts:?}");
        assert!(ranked.iter().all(|c| c.mentions == 1), "{texts:?}");

        let done = ["Write tests for the parser".to_string()];
        let ranked = rank(
            vec![item("Write tests for the exporter", "markdown", 1.0, 1)],
            10,
            &done,
        );
        assert_eq!(ranked.len(), 1, "the exporter task is not done");

        // Under a heading, the notes source puts `(under "Ideas") ` before both tasks. Those
        // words are the same for every task there and must not merge them.
        let body =
            "# Ideas\n- [ ] Write tests for the parser\n- [ ] Write tests for the exporter\n";
        let items =
            crate::sources::lines_with_ideas(body, "markdown", "notes.md", Local::now(), None);
        assert!(
            items
                .iter()
                .all(|i| i.text.starts_with("(under \"Ideas\") "))
        );
        let ranked = rank(items, 10, &[]);
        let texts: Vec<&str> = ranked.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts.len(), 2, "expected two ideas, got {texts:?}");
        assert!(ranked.iter().all(|c| c.mentions == 1), "{texts:?}");
    }

    #[test]
    fn keeps_ideas_apart_that_name_different_versions() {
        for (a, b) in [
            (
                "Upgrade the API server to Node 20",
                "Upgrade the API server to Node 22",
            ),
            (
                "Move the billing API clients to v2",
                "Move the billing API clients to v3",
            ),
        ] {
            let ranked = rank(
                vec![item(a, "markdown", 1.0, 1), item(b, "markdown", 1.0, 1)],
                10,
                &[],
            );
            assert_eq!(ranked.len(), 2, "{a} / {b} were merged");
        }
        // The same version in both is still the same idea.
        let ranked = rank(
            vec![
                item("Upgrade the API server to Node 22", "markdown", 1.0, 1),
                item("upgrade API server to node 22", "claude session", 1.0, 2),
            ],
            10,
            &[],
        );
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].mentions, 2);
    }

    #[test]
    fn merged_ending_uses_latest_session_despite_newer_notes() {
        let text = "build a grok adapter for the overnight runner";
        for (old_status, new_status) in [("not done", "completed"), ("completed", "not done")] {
            let mut old = item(text, "claude session", 2.0, 3);
            old.ended_with = Some(format!("{old_status}, ask older@example.com"));
            let mut new = item(text, "codex session", 2.0, 2);
            new.ended_with = Some(format!("{new_status}, ask builder@example.com"));
            let note = item(text, "markdown", 2.0, 1);
            let items = [old, new, note];
            let expected = format!("{new_status}, ask [redacted]");
            for order in [
                [0, 2, 1],
                [1, 2, 0],
                [2, 0, 1],
                [2, 1, 0],
                [0, 1, 2],
                [1, 0, 2],
            ] {
                let ranked = rank(order.map(|i| items[i].clone()).to_vec(), 10, &[]);
                assert_eq!(ranked.len(), 1);
                let candidate = &ranked[0];
                assert_eq!(
                    candidate.ended_with.as_deref(),
                    Some(expected.as_str()),
                    "{order:?}"
                );
                assert_eq!(candidate.text, text);
                assert_eq!(candidate.mentions, 3);
                assert_eq!(candidate.when, items[2].when);
                assert_eq!(
                    candidate.last_seen,
                    items[2].when.format("%Y-%m-%d").to_string()
                );
                assert_eq!(candidate.id, 1);
            }
        }
    }

    #[test]
    fn drops_already_finished_ideas() {
        let items = vec![
            item(
                "Idea: build a menu bar moon that shows tokens left",
                "markdown",
                2.0,
                1,
            ),
            item(
                "research usage limits of every coding agent",
                "codex session",
                2.0,
                2,
            ),
        ];
        let done = vec!["menu bar moon that shows tokens left".to_string()];
        let ranked = rank(items, 10, &done);
        assert_eq!(ranked.len(), 1);
        assert!(ranked[0].text.contains("usage limits"));
    }
}
